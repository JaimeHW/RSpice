//! What an X-card may say about one Verilog-A instance, and what the instance
//! does with it.
//!
//! Two properties, both of them "this card is an instance card like any
//! other":
//!
//! * an instance parameter expression is evaluated in the context every other
//!   element's is — the deck's `.param` scope, `TEMPER`/`TNOM`/`VT`, and the
//!   draw a statistical `.param` made for this build — so the same expression
//!   on an X card and on a resistor resolves to the same number;
//! * an instance runs at the temperature its own card names. `TEMP=` is
//!   absolute Celsius, `DTEMP=`/`TRISE=` are one offset from the circuit
//!   temperature in kelvin, and a master that declares one of those names owns
//!   it — the engine applies no temperature of its own, exactly as it steps
//!   aside from `m` for a master declaring `m`.
//!
//! Both routes are pinned: adding a process to a module must not change what
//! its card may say. The refusals these rules imply live beside the rest of
//! the seam's typed diagnostics in `veriloga_elaboration_diagnostics`.

use rspice_core::NoAbort;
use rspice_core::{Engine, Netlist, SimulationConfig};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static MODEL_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// A `.va` written to a unique path, deleted when the guard drops.
///
/// The uniqueness matters: the engine's Verilog-A cache is keyed by canonical
/// path, so two tests sharing a filename would share a cache entry.
struct ModelFile(PathBuf);

impl ModelFile {
    fn new(name: &str, source: &str) -> Self {
        let sequence = MODEL_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let mut path = std::env::temp_dir();
        path.push(format!(
            "rspice_instance_params_{name}_{}_{sequence}.va",
            std::process::id()
        ));
        let mut file = std::fs::File::create(&path).expect("create model file");
        file.write_all(source.as_bytes()).expect("write model");
        Self(path)
    }

    fn deck_path(&self) -> String {
        self.0.display().to_string().replace('\\', "/")
    }
}

impl Drop for ModelFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn node_voltage(deck: &str, node: &str) -> f64 {
    let netlist = Netlist::parse(deck).expect("the deck parses");
    let result = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .unwrap_or_else(|error| panic!("the operating point must solve: {error}\n{deck}"));
    result
        .try_voltage_named(node)
        .unwrap_or_else(|| panic!("missing node {node} in {:?}", result.node_names))
}

fn refusal(deck: &str) -> String {
    let netlist = Netlist::parse(deck).expect("the deck parses");
    Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .expect_err("the deck must be refused")
        .to_string()
}

/// A conductance the card sets, and nothing else.
const VRES: &str = r#"
`include "disciplines.vams"
module vres(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 1000.0 from (0:inf);
    analog I(p, n) <+ V(p, n) / r;
endmodule
"#;

/// A resistance proportional to the device's own operating temperature:
/// `r` ohms at 300 K, so the operating point reads the temperature back.
const VTRES: &str = r#"
`include "disciplines.vams"
module vtres(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 1000.0 from (0:inf);
    analog I(p, n) <+ V(p, n) * 300.0 / (r * $temperature);
endmodule
"#;

/// The same law, with `dtemp` declared by the master. The engine must leave
/// the name to the module: the resistance moves with the parameter and not
/// with the device's temperature.
const OWN_DTEMP: &str = r#"
`include "disciplines.vams"
module owndt(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 1000.0 from (0:inf);
    parameter real dtemp = 0.0;
    analog I(p, n) <+ V(p, n) * (1.0 + dtemp) * 300.0 / (r * $temperature);
endmodule
"#;

/// [`VTRES`] with a process, so the same card takes the mixed route.
const MIXED_TRES: &str = r#"
`include "disciplines.vams"
module mtres(p, n, q);
    inout p, n;
    electrical p, n;
    output q;
    reg q;
    parameter real r = 1000.0 from (0:inf);
    initial q = 1'b0;
    always #5 q = ~q;
    analog I(p, n) <+ V(p, n) * 300.0 / (r * $temperature);
endmodule
"#;

/// The divider voltage a `1k` upper leg and a resistance `lower` produce.
fn divided(lower: f64) -> f64 {
    lower / (1000.0 + lower)
}

fn assert_close(what: &str, actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() <= 1e-7 * expected.abs().max(1.0),
        "{what}: got {actual}, expected {expected}"
    );
}

/// The EKV source declares M. With WETA zero its channel equation
/// isolates any unwanted second multiplication by the simulator.
#[test]
fn ekv26_source_m_against_explicit_parallel_devices() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../models/veriloga/ekv26_2.6/ekv26_SDext_Verilog-A.va");
    let path = path.to_string_lossy().replace('\\', "/");
    let deck = format!(
        "* EKV26 source owns M\n.options gmin=0\n.hdl \"{path}\"\n\
         .model nek ekv_va (VTO=0.5 KP=100u GAMMA=0.6 PHI=0.7 WETA=0)\n\
         VG g 0 1\nVA a 0 1\nVB b 0 1\nVC c 0 1\n\
         X1 a g 0 0 nek L=1u W=10u M=1\n\
         X2 b g 0 0 nek L=1u W=10u M=2\n\
         X3 c g 0 0 nek L=1u W=10u\n\
         X4 c g 0 0 nek L=1u W=10u\n.op\n.end\n"
    );
    let result = Engine::default()
        .run_dc_op(&Netlist::parse(&deck).unwrap())
        .unwrap();
    let one = result.branch_current_named("va").unwrap();
    let two = result.branch_current_named("vb").unwrap();
    let parallel = result.branch_current_named("vc").unwrap();
    assert!(one.abs() > 1e-6);
    assert!((parallel / one - 2.).abs() < 1e-9, "{parallel} vs {one}");
    assert!((two / one - 1.).abs() < 1e-9, "{two} vs {one}");
}

/// The same expression on an X card and on a resistor must resolve to the
/// same number, because both go through the same evaluation context.
///
/// The card used to be evaluated against the bare `.param` scope, so an
/// instance naming `TEMPER` or `VT` — the two scalars any other element's
/// expressions may name — failed to elaborate at all.
#[test]
fn an_instance_expression_resolves_where_a_resistors_does() {
    let model = ModelFile::new("expression_scope", VRES);
    // A divider whose two legs are the same expression: it reads 0.5 only if
    // the X card and the resistor agreed on the value.
    let divider = |expression: &str, options: &str| {
        format!(
            "* one expression, two element families\n\
             {options}\n\
             v1 in 0 dc 1.0\n\
             x1 in out vres r={expression}\n\
             r2 out 0 {expression}\n\
             .va \"{}\" vres\n\
             .op\n\
             .end\n",
            model.deck_path()
        )
    };

    for (expression, options) in [
        ("{2000*TEMPER/54}", ".options temp=54"),
        ("{2000*TEMP/54}", ".options temp=54"),
        ("{vt*1e5}", ".options temp=27"),
        ("{1000*27/TNOM}", ".options tnom=27"),
    ] {
        assert_close(
            expression,
            node_voltage(&divider(expression, options), "out"),
            0.5,
        );
    }
}

/// The statistical draw a `.param` made for this build is one draw, and the
/// instance card sees the same one its neighbours do.
#[test]
fn an_instance_expression_sees_the_draw_the_rest_of_the_deck_sees() {
    let model = ModelFile::new("statistical_scope", VRES);
    let deck = format!(
        "* one agauss draw, read by an X card and a resistor\n\
         .options seed=7\n\
         .param rv={{agauss(1000,100,1)}}\n\
         v1 in 0 dc 1.0\n\
         x1 in out vres r={{rv}}\n\
         r2 out 0 {{rv}}\n\
         .va \"{}\" vres\n\
         .op\n\
         .end\n",
        model.deck_path()
    );
    assert_close("agauss draw", node_voltage(&deck, "out"), 0.5);
}

/// Each output observes a separate binding. The module owns m, even on a
/// card carrying an engine temperature override.
const TEMPERATURE_PROBE: &str = r#"
`include "disciplines.vams"
module probe(t,a,b,c);
    inout t,a,b,c;
    electrical t,a,b,c;
    parameter real t1=0, m=0, vth=0;
    parameter real pa[0:2]='{0.0,0.0,0.0};
    analog begin
        V(t)<+$temperature-273.15;
        V(a)<+t1+pa[0];
        V(b)<+m+pa[1];
        V(c)<+vth+pa[2];
    end
endmodule
"#;

fn check_probe(result: &rspice_core::SimulationResult, expected: [f64; 4], deck: &str) {
    for (node, value) in ["t", "a", "b", "c"].into_iter().zip(expected) {
        assert_close(
            &format!("V({node}) in {deck}"),
            result.try_voltage_named(node).unwrap(),
            value,
        );
    }
}

fn thermal_voltage(celsius: f64) -> f64 {
    rspice_core::constants::thermal_voltage(celsius + 273.15)
}

#[test]
fn instance_and_model_expressions_follow_the_device_temperature() {
    let source = ModelFile::new("temperature", TEMPERATURE_PROBE);
    let check = |options: &str, body: &str, expected| {
        let deck = format!(
            "* temperature\n.va \"{}\"\n{options}\n{body}\n.op\n.end\n",
            source.deck_path()
        );
        let netlist = Netlist::parse(&deck).unwrap();
        let result = Engine::default().run_dc_op(&netlist).unwrap();
        check_probe(&result, expected, &deck);
    };
    let values = "t1={TEMP} m={TEMPER} vth={VT}";
    for (options, ambient) in [
        ("", 27.),
        (".options temp=27", 27.),
        (".options temp=21", 21.),
    ] {
        for (control, temp) in [("", ambient), ("temp=70", 70.), ("dtemp=10", ambient + 10.)] {
            let expected = [temp, temp, temp, thermal_voltage(temp)];
            check(
                options,
                &format!("X1 t a b c probe {control} {values}"),
                expected,
            );
            check(
                options,
                &format!(".model th probe ({values})\nX1 t a b c th {control}"),
                expected,
            );
        }
    }
    // A binding equal to the ambient value is still a user parameter.
    check(
        ".options temp=21\n.param temp=21 vt=35m",
        &format!("X1 t a b c probe temp=70 {values}"),
        [70., 21., 70., 0.035],
    );
    check(
        ".options temp=21\n.param vt={base+1m} base=34m",
        &format!(".model th probe {values}\nX1 t a b c th temp=70"),
        [70., 70., 70., 0.035],
    );
    for body in [
        "X1 t a b c probe trise=10 pa=[{TEMP} {TEMPER} {VT}]",
        ".model th probe pa=[{TEMP} {TEMPER} {VT}]\nX1 t a b c th temp={TEMP+10}",
    ] {
        check(
            ".options temp=21",
            body,
            [31., 31., 31., thermal_voltage(31.)],
        );
    }
}

#[test]
fn nested_overrides_keep_local_parameters_and_functions() {
    let source = ModelFile::new("local_temperature", TEMPERATURE_PROBE);
    for leaf in [
        "X1 t a b c probe dtemp=10 t1={local(shift)} m={TEMPER} vth={VT}",
        ".model th probe t1={local(shift)} m={TEMPER} vth={VT}\nX1 t a b c th dtemp=10",
    ] {
        let deck = format!(
            "* scoped temperature\n.va \"{}\"\n.options temp=21\n\
             .subckt wrap t a b c params: temper=14 shift=1\n\
             .func local(x) {{x+TEMP}}\n{leaf}\n.ends\n\
             Xw t a b c wrap shift=3\n.op\n.end\n",
            source.deck_path()
        );
        let netlist = Netlist::parse(&deck).unwrap();
        let result = Engine::default().run_dc_op(&netlist).unwrap();
        check_probe(&result, [31., 34., 14., thermal_voltage(31.)], &deck);
    }
}

#[test]
fn dc_and_step_temperature_points_retarget_instance_expressions() {
    use rspice_core::netlist::AnalysisCommand;
    let source = ModelFile::new("swept_temperature", TEMPERATURE_PROBE);
    for (parameters, authored) in [("", None), (".param temper=14", Some(14.))] {
        let deck = format!(
            "* swept temperature\n.va \"{}\"\n.options temp=21\n{parameters}\n\
         .model th probe t1={{TEMP}} m={{TEMPER}} vth={{VT}}\n\
         X1 t a b c th dtemp=10\n.step temp list 15 25\n.op\n.end\n",
            source.deck_path()
        );
        let netlist = Netlist::parse(&deck).unwrap();
        let engine = Engine::default();
        let check = |ambient, result: &rspice_core::SimulationResult| {
            let temp = ambient + 10.;
            check_probe(
                result,
                [temp, temp, authored.unwrap_or(temp), thermal_voltage(temp)],
                &deck,
            );
        };
        let dc = engine
            .run_dc_sweep(&netlist, "temp", 15., 25., 10.)
            .unwrap();
        assert_eq!(dc.len(), 2);
        for (ambient, result) in dc {
            check(ambient, &result);
        }
        let AnalysisCommand::Step(step) = &netlist.analyses[0] else {
            panic!("missing step")
        };
        let points = engine
            .step_netlists_for_command(&netlist, step, &[15., 25.])
            .unwrap();
        assert_eq!(points.len(), 2);
        for (ambient, point) in points {
            check(ambient, &engine.run_dc_op(&point).unwrap());
        }
    }
}

/// `TEMP`, `DTEMP` and `TRISE` on the card reach the device, and mean what
/// they mean everywhere else.
#[test]
fn an_instance_runs_at_the_temperature_its_card_names() {
    let model = ModelFile::new("instance_temperature", VTRES);
    let deck = |tail: &str, circuit_celsius: f64| {
        format!(
            "* a temperature-dependent master under an instance temperature\n\
             .options temp={circuit_celsius}\n\
             v1 in 0 dc 1.0\n\
             r1 in out 1k\n\
             x1 out 0 vtres r=1k{tail}\n\
             .va \"{}\" vtres\n\
             .op\n\
             .end\n",
            model.deck_path()
        )
    };

    let nominal = node_voltage(&deck("", 27.0), "out");
    let heated = node_voltage(&deck("", 37.0), "out");
    assert_close("27 C", nominal, divided(1000.0 * 300.15 / 300.0));
    assert!(
        (heated - nominal).abs() > 1e-6,
        "the fixture must be able to tell 27 C from 37 C: {heated} vs {nominal}"
    );

    for tail in [
        " dtemp=10",
        " trise=10",
        " temp=37",
        // One offset spelled twice with one value is one offset.
        " dtemp=10 trise=10",
        // An absolute temperature wins over an offset, as it does for a
        // passive instance.
        " temp=37 dtemp=100",
        // The card's own expressions resolve here too.
        " dtemp={5+5}",
    ] {
        assert_close(tail, node_voltage(&deck(tail, 27.0), "out"), heated);
    }
}

#[test]
fn analog_and_mixed_validate_defaults_at_instance_temperature_and_multiplicity() {
    for (source, name, pins) in [(VTRES, "vtres", "out 0"), (MIXED_TRES, "mtres", "out 0 q")] {
        let source = source
            .replace(
                "parameter real r = 1000.0 from (0:inf);",
                "parameter real t = $temperature from [330:450];
                 parameter real copies = $mfactor from [2:4];
                 parameter real r = 1000.0 * copies;",
            )
            .replace("300.0 / (r * $temperature)", "t / (r * $temperature)");
        let model = ModelFile::new(name, &source);
        let deck = |tail: &str| {
            format!(
                "* defaults see the same context as the analog equation\n\
                 v1 in 0 dc 1.0\n\
                 r1 in out 1k\n\
                 x1 {pins} {name} {tail}\n\
                 rq q 0 1k\n\
                 .va \"{}\" {name}\n\
                 .op\n\
                 .end\n",
                model.deck_path()
            )
        };
        assert_close(name, node_voltage(&deck("temp=100 m=3"), "out"), 0.5);
        for (tail, parameter) in [("temp=27 m=3", "t"), ("temp=100 m=5", "copies")] {
            let error = refusal(&deck(tail));
            assert!(error.contains(&format!("'{parameter}'")), "{name}: {error}");
        }
    }
}

/// A master that declares the name keeps it, and the engine heats nothing.
#[test]
fn a_master_declaring_a_temperature_offset_owns_the_name() {
    let model = ModelFile::new("own_dtemp", OWN_DTEMP);
    let deck = format!(
        "* dtemp is this master's own parameter\n\
         .options temp=27\n\
         v1 in 0 dc 1.0\n\
         r1 in out 1k\n\
         x1 out 0 owndt r=1k dtemp=1\n\
         .va \"{}\" owndt\n\
         .op\n\
         .end\n",
        model.deck_path()
    );
    // The parameter doubles the conductance; the device stays at 27 C. Had
    // the engine also read the name as an offset, the leg would have been
    // 1k*301.15/(300*2) instead of 1k*300.15/(300*2).
    assert_close(
        "model-owned dtemp",
        node_voltage(&deck, "out"),
        divided(1000.0 * 300.15 / (300.0 * 2.0)),
    );
}

/// The mixed route reads the same card the analog route does.
#[test]
fn a_mixed_instance_runs_at_the_temperature_its_card_names() {
    let model = ModelFile::new("mixed_temperature", MIXED_TRES);
    let deck = |tail: &str, circuit_celsius: f64| {
        format!(
            "* a mixed master under an instance temperature\n\
             .options temp={circuit_celsius}\n\
             v1 in 0 dc 1.0\n\
             r1 in out 1k\n\
             x1 out 0 q mtres{tail}\n\
             rq q 0 1k\n\
             .va \"{}\" mtres\n\
             .op\n\
             .end\n",
            model.deck_path()
        )
    };

    let nominal = node_voltage(&deck(" r=1k", 27.0), "out");
    let heated = node_voltage(&deck(" r=1k", 37.0), "out");
    assert!(
        (heated - nominal).abs() > 1e-6,
        "the mixed fixture must be able to tell 27 C from 37 C: {heated} vs {nominal}"
    );
    for tail in [" r=1k dtemp=10", " r=1k trise=10", " r=1k temp=37"] {
        assert_close(tail, node_voltage(&deck(tail, 27.0), "out"), heated);
    }
    // And the expression context is the analog route's: a mixed card naming
    // TEMPER resolves rather than failing to elaborate.
    assert_close(
        "mixed TEMPER",
        node_voltage(&deck(" r={1000*TEMPER/27}", 27.0), "out"),
        nominal,
    );
}

/// `m` keeps its meaning: the carve-out this file adds to is the same one.
#[test]
fn the_multiplicity_carve_out_is_unchanged() {
    let model = ModelFile::new("multiplicity", VRES);
    let deck = format!(
        "* m=4 on a master that declares no m\n\
         v1 in 0 dc 1.0\n\
         x1 in out vres r=1k\n\
         x2 out 0 vres r=4k m=4 dtemp=10\n\
         .va \"{}\" vres\n\
         .op\n\
         .end\n",
        model.deck_path()
    );
    assert_close("m=4 divider", node_voltage(&deck, "out"), 0.5);
}

/// A temperature offset given twice with two values is two answers, and the
/// refusal says which two spellings disagreed.
#[test]
fn one_offset_spelled_twice_with_two_values_is_refused() {
    let model = ModelFile::new("offset_conflict", VTRES);
    let message = refusal(&format!(
        "* dtemp and trise are one parameter\n\
         v1 in 0 dc 1.0\n\
         r1 in out 1k\n\
         x1 out 0 vtres r=1k dtemp=10 trise=20\n\
         .va \"{}\" vtres\n\
         .op\n\
         .end\n",
        model.deck_path()
    ));
    assert!(
        message.contains("DTEMP") && message.contains("TRISE"),
        "the refusal must name both spellings: {message}"
    );
}

/// A conductance whose resistance has two aliases.
const VALIAS: &str = r#"
`include "disciplines.vams"
module valias(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 1000.0 from (0:inf);
    aliasparam ralias = r;
    aliasparam rbis = r;
    analog I(p, n) <+ V(p, n) / r;
endmodule
"#;

/// Verilog-AMS 2.4 section 3.4.7: a card sets a parameter by its name or by
/// one alias. Its name and an alias, or two aliases, are an error even when
/// the values agree; the last spelling used to win silently.
#[test]
fn a_parameter_set_by_its_name_and_an_alias_is_refused() {
    let model = ModelFile::new("alias_conflict", VALIAS);
    let deck = |card: &str| {
        format!(
            "* a parameter and its aliases\n\
             v1 in 0 dc 1.0\n\
             r1 in out 1k\n\
             x1 out 0 valias {card}\n\
             .va \"{}\" valias\n\
             .op\n\
             .end\n",
            model.deck_path()
        )
    };
    assert_close(
        "one alias sets the parameter",
        node_voltage(&deck("ralias=3k"), "out"),
        divided(3000.0),
    );
    for (card, first, second) in [
        ("r=3k ralias=9k", "r", "ralias"),
        ("ralias=3k rbis=3k", "ralias", "rbis"),
    ] {
        let message = refusal(&deck(card)).to_ascii_lowercase();
        assert!(
            message.contains(&format!(
                "parameter 'r' is set twice, as '{first}' and as '{second}'"
            )),
            "{card}: {message}"
        );
    }
}

/// A string parameter selecting the law: `half` halves the resistance.
const VMODE: &str = r#"
`include "disciplines.vams"
module vmode(p, n);
    inout p, n;
    electrical p, n;
    parameter string mode = "full";
    parameter real r = 1000.0 from (0:inf);
    analog begin
        if (mode == "half")
            I(p, n) <+ V(p, n) / (r / 2.0);
        else
            I(p, n) <+ V(p, n) / r;
    end
endmodule
module vmode_top(p, n);
    inout p, n;
    electrical p, n;
    parameter string inner = "full";
    vmode #(.mode(inner)) u1(p, n);
endmodule
module vmode_fixed(p, n);
    inout p, n;
    electrical p, n;
    vmode #(.mode("half")) u1(p, n);
endmodule
"#;

/// A string override on the card reaches a string parameter, and a source
/// instance's string override reaches its child, each specializing the
/// source (the hierarchy keys a closed override by its value, `str:`).
#[test]
fn a_string_parameter_takes_its_override_from_the_card_and_from_the_source() {
    let model = ModelFile::new("string_mode", VMODE);
    let out = |card: &str| {
        node_voltage(
            &format!(
                "* a string parameter\nv1 in 0 dc 1.0\nr1 in out 1k\n{card}\n\
                 .va \"{}\" module=vmode\n.va \"{}\" module=vmode_top\n\
                 .va \"{}\" module=vmode_fixed\n.op\n.end\n",
                model.deck_path(),
                model.deck_path(),
                model.deck_path()
            ),
            "out",
        )
    };
    let full = 0.5;
    let half = 500.0 / 1500.0;
    assert_close("default", out("x1 out 0 vmode"), full);
    assert_close("card half", out("x1 out 0 vmode mode=\"half\""), half);
    assert_close("card full", out("x1 out 0 vmode mode=\"full\""), full);
    assert_close("source half", out("x1 out 0 vmode_fixed"), half);
    assert_close(
        "through the hierarchy",
        out("x1 out 0 vmode_top inner=\"half\""),
        half,
    );
    assert_close("hierarchy default", out("x1 out 0 vmode_top"), full);
    // Two cards, two strings, two specializations of one master.
    let netlist = Netlist::parse(&format!(
        "* two strings\nv1 in 0 dc 1.0\nr1 in a 1k\nr2 in b 1k\n\
         x1 a 0 vmode mode=\"half\"\nx2 b 0 vmode mode=\"full\"\n\
         .va \"{}\" module=vmode\n.op\n.end\n",
        model.deck_path()
    ))
    .unwrap();
    let result = Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .unwrap();
    assert_close("x1", result.try_voltage_named("a").unwrap(), half);
    assert_close("x2", result.try_voltage_named("b").unwrap(), full);
    // A string is not a number, and a number is not a string.
    let message = refusal(&format!(
        "* a number for a string\nv1 in 0 dc 1.0\nr1 in out 1k\nx1 out 0 vmode mode=2\n\
         .va \"{}\" module=vmode\n.op\n.end\n",
        model.deck_path()
    ));
    assert!(
        message.contains("mode") && message.contains("string"),
        "{message}"
    );
    let message = refusal(&format!(
        "* a string for a number\nv1 in 0 dc 1.0\nr1 in out 1k\nx1 out 0 vmode r=\"big\"\n\
         .va \"{}\" module=vmode\n.op\n.end\n",
        model.deck_path()
    ));
    assert!(
        message.contains("'r'") && message.contains("string"),
        "{message}"
    );
}

/// One level of a recursive ladder conducts `count` mA/V into its own `mid`;
/// the recursion ends in one plain unit where the generate stops.
const LADDER: &str = r#"
`include "disciplines.vams"
module unit(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ V(p, n) / 1000.0;
endmodule
module ladder(p, n);
    inout p, n;
    electrical p, n, mid;
    parameter integer count = 3 from [1:inf);
    analog I(p, mid) <+ V(p, mid) * count / 1000.0;
    generate if (count > 1) begin : more
        ladder #(.count(count - 1)) rest (mid, n);
    end else begin : last
        unit tail (mid, n);
    end endgenerate
endmodule
"#;

/// [`LADDER`] reading its level through an initial block, so the same card
/// takes the mixed route.
const MIXED_LADDER: &str = r#"
`include "disciplines.vams"
module unit(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ V(p, n) / 1000.0;
endmodule
module ladder(p, n);
    inout p, n;
    electrical p, n, mid;
    parameter integer count = 3 from [1:inf);
    integer level;
    initial level = count;
    analog I(p, mid) <+ V(p, mid) * level / 1000.0;
    generate if (count > 1) begin : more
        ladder #(.count(count - 1)) rest (mid, n);
    end else begin : last
        unit tail (mid, n);
    end endgenerate
endmodule
"#;

/// A recursive hierarchy elaborates as deep as its card says, and each level
/// keeps its own closed `count`: the lower leg is 1k·(1/count + … + 1/1) for
/// the levels and 1k for the tail. A level that read another's value, or a
/// depth the card did not name, reads a different divider.
#[test]
fn a_recursive_hierarchy_elaborates_the_depth_its_card_names() {
    for (name, source) in [("ladder", LADDER), ("mixed_ladder", MIXED_LADDER)] {
        let model = ModelFile::new(name, source);
        for (card, levels) in [("", 3_u32), ("count=4", 4), ("count=1", 1)] {
            let deck = format!(
                "* a recursive ladder\nv1 in 0 dc 1.0\nr1 in out 1k\nx1 out 0 ladder {card}\n\
                 .va \"{}\" module=ladder\n.op\n.end\n",
                model.deck_path()
            );
            let lower = 1000.0 * (1..=levels).map(|k| 1.0 / f64::from(k)).sum::<f64>() + 1000.0;
            assert_close(
                &format!("{name} {card}"),
                node_voltage(&deck, "out"),
                divided(lower),
            );
        }
    }
}

/// A resistor with a model parameter, an instance parameter and an alias.
const CARD_MODULE: &str = r#"`include "disciplines.vams"
module cardres(p, n);
    inout p, n; electrical p, n;
    parameter real r = 1k from (0:inf);
    aliasparam res = r;
    (* type = "instance" *) parameter real w = 1;
    parameter real pa[0:1] = '{1.0, 2.0};
    analog I(p, n) <+ V(p, n) * w * pa[0] / (r * pa[1] / 2.0);
endmodule
"#;

/// The device divides 1 V against 1 kOhm, which gives its conductance exactly.
fn conductance_of_node_b(deck: &str) -> f64 {
    let voltage = node_voltage(deck, "b");
    (1.0 - voltage) / (1e3 * voltage)
}

fn device_conductance(master_line: &str, model_line: &str, source: &ModelFile) -> f64 {
    conductance_of_node_b(&format!(
        "model card\n.hdl \"{}\"\n{model_line}\nV1 a 0 1\nR1 a b 1k\n{master_line}\n.end\n",
        source.deck_path()
    ))
}

#[test]
fn instance_query_binds_device_and_child_names_on_cache_reuse() {
    let file = ModelFile::new(
        "identity",
        r#"
module leaf(p);
    inout p; electrical p;
    analog V(p) <+ ($simparam$str("instance") == "X1" ? 1 : 0)
        + ($simparam$str("instance") == "Xouter.Xsub" ? 2 : 0)
        + ($simparam$str("instance") == "Xtop.group[0].u" ? 4 : 0)
        + ($simparam$str("instance") == "Xtop.odd-name" ? 8 : 0)
        + ($simparam$str("module") != "leaf" ? 16 : 0);
endmodule
module holder(a,b);
    inout a,b; electrical a,b;
    genvar i;
    generate for (i=0; i<1; i=i+1) begin : group
        leaf u(a);
    end endgenerate
    leaf \odd-name (b);
endmodule
"#,
    );
    let deck = |name: &str| {
        format!(
            "name query\n.hdl \"{}\"\n.subckt wrap n\nXsub n leaf\n.ends\nX1 a leaf\n{name} b leaf\nXouter c wrap\nXtop d e holder\n.op\n.end\n",
            file.deck_path()
        )
    };
    for name in ["X2", "Xchanged", "X2"] {
        let netlist = Netlist::parse(&deck(name)).unwrap();
        let result = Engine::default().run_dc_op(&netlist).unwrap();
        for (node, voltage) in [("a", 1.), ("b", 0.), ("c", 2.), ("d", 4.), ("e", 8.)] {
            assert_close(node, result.try_voltage_named(node).unwrap(), voltage);
        }
    }
}

#[test]
fn interval_sets_agree_on_model_instance_and_sweep_values() {
    use rspice_core::netlist::AnalysisCommand;
    let source = ModelFile::new(
        "interval_cards",
        "module bands(p,n); inout p,n; electrical p,n;
         parameter real mscale=1 from [0:1] from [3:4] exclude 3.5;
         (* type=\"instance\" *) parameter real w=2 from [0:1] from [3:4] exclude (3.25:3.75);
         analog I(p,n)<+mscale*w*V(p,n)/1000; endmodule",
    );
    assert_close(
        "overridden placeholder",
        device_conductance(
            "X1 b 0 configured w=3",
            ".model configured bands mscale=4",
            &source,
        ),
        0.012,
    );
    for (model, instance) in [
        ("2", "w=3"),
        ("3.5", "w=3"),
        ("3", ""),
        ("1", "w=2"),
        ("1", "w=3.5"),
    ] {
        let deck = format!(
            "bands\n.hdl \"{}\"\n.model configured bands mscale={model}\nV1 b 0 1\nX1 b 0 configured {instance}\n.end\n",
            source.deck_path()
        );
        let message = refusal(&deck);
        assert!(
            message.contains("from [0:1]") || message.contains("excluded"),
            "{message}"
        );
    }
    let deck = format!(
        "sweep\n.hdl \"{}\"\n.param width=1\nV1 a 0 1\nR1 a b 1k\nX1 b 0 bands w={{width}}\n.step param width list 1 2 3\n.op\n.end\n",
        source.deck_path()
    );
    let netlist = Netlist::parse(&deck).unwrap();
    let AnalysisCommand::Step(step) = &netlist.analyses[0] else {
        panic!("missing step")
    };
    let engine = Engine::default();
    let points = engine
        .step_netlists_for_command(&netlist, step, &[1., 2., 3.])
        .unwrap();
    assert_eq!(points.len(), 3);
    for (w, point) in points {
        let result = engine.run_dc_op(&point);
        if w == 2. {
            assert!(result.unwrap_err().to_string().contains("from [0:1]"));
        } else {
            assert_close(
                "point",
                result.unwrap().try_voltage_named("b").unwrap(),
                1. / (1. + w),
            );
        }
    }
}

/// A `.model` card binds a module the way Spectre's `model` statement and an
/// ngspice OSDI `.model` do: `X` and `N` both name it, and the card's values
/// reach the device.
#[test]
fn a_model_card_binds_a_verilog_a_module_under_both_letters() {
    let source = ModelFile::new("card", CARD_MODULE);
    for letter in ["X", "N"] {
        assert_close(
            letter,
            device_conductance(
                &format!("{letter}1 b 0 myr"),
                ".model myr cardres r=2k",
                &source,
            ),
            1.0 / 2000.0,
        );
    }
    // A card is a master of its own: its name is what the instance writes.
    assert_close(
        "card named after its module",
        device_conductance("X1 b 0 cardres", ".model cardres cardres r=4k", &source),
        1.0 / 4000.0,
    );
    assert_close(
        "alias on the card",
        device_conductance("X1 b 0 myr", ".model myr cardres res=5k", &source),
        1.0 / 5000.0,
    );
}

/// An instance of a card sets instance parameters only; the model parameters
/// are the card's. Direct instantiation keeps every parameter settable.
#[test]
fn an_instance_of_a_card_sets_only_instance_parameters() {
    let source = ModelFile::new("scope", CARD_MODULE);
    assert_close(
        "instance parameter on the instance",
        device_conductance("X1 b 0 myr w=3", ".model myr cardres r=2k", &source),
        3.0 / 2000.0,
    );
    assert_close(
        "an instance value replaces the card's value of an instance parameter",
        device_conductance("X1 b 0 myr w=3", ".model myr cardres r=2k w=9", &source),
        3.0 / 2000.0,
    );
    assert_close(
        "direct instance sets a model parameter",
        device_conductance("X1 b 0 cardres r=2k w=3", "", &source),
        3.0 / 2000.0,
    );
    let deck = format!(
        "model card\n.hdl \"{}\"\n.model myr cardres r=2k\nV1 a 0 1\nX1 a 0 myr r=5k\n.end\n",
        source.deck_path()
    );
    let message = refusal(&deck);
    assert!(
        message.contains("parameter 'r' is a model parameter")
            && message.to_ascii_lowercase().contains("model card 'myr'"),
        "{message}"
    );
    let deck = format!(
        "model card\n.hdl \"{}\"\n.model myr cardres nosuch=1\nV1 a 0 1\nX1 a 0 myr\n.end\n",
        source.deck_path()
    );
    let message = refusal(&deck);
    assert!(message.contains("unknown parameter 'NOSUCH'"), "{message}");
}

/// A card written inside a subcircuit takes that instance's parameter values.
#[test]
fn a_scoped_model_card_takes_its_instances_parameter_values() {
    let source = ModelFile::new("scoped", CARD_MODULE);
    let deck = format!(
        "scoped card\n.hdl \"{}\"\n.subckt cell x params: rval=1k\n\
         .model inner cardres r={{rval*2}}\nX1 x 0 inner\n.ends\n\
         V1 a 0 1\nR1 a b 1k\nXU1 b cell params: rval=3k\n.end\n",
        source.deck_path()
    );
    assert_close(
        "subcircuit-scoped card",
        conductance_of_node_b(&deck),
        1.0 / 6000.0,
    );
}

#[test]
fn a_specialized_parameter_array_reaches_defaults_and_child_overrides() {
    let source = ModelFile::new(
        "array_dependencies",
        r#"`include "disciplines.vams"
module child(p,n); inout p,n; electrical p,n;
    parameter real k=1;
    analog I(p,n)<+V(p,n)*k/1000.0;
endmodule
module parent(p,n); inout p,n; electrical p,n;
    parameter real g[0:1]='{3,4};
    parameter real copy[1:0]='{g[1],g[0]};
    parameter real z=copy[1];
    child #(.k(copy[0])) c(p,n);
    analog I(p,n)<+V(p,n)*z/1000.0;
endmodule"#,
    );
    for (line, card, expected) in [
        ("X1 b 0 parent", "", 7.),
        ("X1 b 0 parent g=[5 8]", "", 13.),
        ("X1 b 0 configured", ".model configured parent g=[6 9]", 15.),
        ("X1 b 0 parent g=[5 8] z=12", "", 17.),
    ] {
        assert_close(
            line,
            device_conductance(line, card, &source),
            expected / 1000.,
        );
    }
}

/// Every spelling of an array value overrides every element; a card sets one
/// as well; a wrong length or a scalar is refused by name.
#[test]
fn a_parameter_array_takes_its_elements_from_the_instance_or_the_card() {
    let source = ModelFile::new("arrays", CARD_MODULE);
    for (spelling, expected) in [
        ("pa=[4 2]", 4.0 / 1000.0),
        ("pa=[4,2]", 4.0 / 1000.0),
        ("pa='{4,2}'", 4.0 / 1000.0),
        ("pa=[3 6]", 1.0 / 1000.0),
        ("pa=[{1+1} 2]", 2.0 / 1000.0),
    ] {
        assert_close(
            spelling,
            device_conductance(&format!("X1 b 0 cardres {spelling}"), "", &source),
            expected,
        );
    }
    assert_close(
        "card",
        device_conductance("X1 b 0 myr", ".model myr cardres pa=[4 2]", &source),
        4.0 / 1000.0,
    );
    for (line, expected) in [
        ("X1 a 0 cardres pa=[1 2 3]", "pa"),
        (
            "X1 a 0 cardres pa=2",
            "is an array and takes a value such as [1 2 3]",
        ),
        (
            "X1 a 0 cardres r=[1 2]",
            "is not an array and takes one value",
        ),
    ] {
        let deck = format!(
            "arrays\n.hdl \"{}\"\nV1 a 0 1\n{line}\n.end\n",
            source.deck_path()
        );
        let message = refusal(&deck);
        assert!(message.contains(expected), "{line}: {message}");
    }
}

const PARAMSETS: &str = r#"`include "disciplines.vams"
module res(p, n);
    inout p, n; electrical p, n;
    parameter real r = 1k;
    analog I(p, n) <+ V(p, n) / r;
endmodule
paramset rsmall res;
    parameter real w = 1u from (0:inf);
    .r = 100 / w * 1u;
endparamset
paramset rr res;
    parameter real w = 1u from (0:1u];
    .r = 100;
endparamset
paramset rr res;
    parameter real w = 2u from (1u:inf);
    .r = 200;
endparamset
paramset tied res;
    parameter real w = 1;
    .r = 300;
endparamset
paramset tied res;
    parameter real w = 2;
    .r = 400;
endparamset
paramset fewer res;
    parameter real w = 1;
    parameter real l = 1;
    .r = 500;
endparamset
paramset fewer res;
    parameter real w = 1;
    .r = 600;
endparamset
"#;

/// Every module of a loaded source is available, and an instance or card names
/// the one it wants; a paramset's parameters are the instance's.
#[test]
fn an_instance_selects_a_module_or_paramset_from_a_source_declaring_several() {
    let source = ModelFile::new("paramsets", PARAMSETS);
    assert_close(
        "paramset",
        device_conductance("X1 b 0 rsmall w=2u", "", &source),
        1.0 / 50.0,
    );
    assert_close(
        "the module beside it",
        device_conductance("X1 b 0 res r=250", "", &source),
        1.0 / 250.0,
    );
    assert_close(
        "a card of a paramset",
        device_conductance("N1 b 0 psc", ".model psc rsmall w=4u", &source),
        1.0 / 25.0,
    );
}

#[test]
fn instances_select_effective_modules_from_headers_and_deck_macros() {
    let first = ModelFile::new(
        "one",
        "module one(p); inout p; electrical p; analog I(p)<+V(p); endmodule",
    );
    let second = ModelFile::new(
        "two",
        "module two(p); inout p; electrical p; analog I(p)<+2*V(p); endmodule",
    );
    let headers = format!(
        "`include \"{}\"\n`include \"{}\"\n",
        first.0.file_name().unwrap().to_str().unwrap(),
        second.0.file_name().unwrap().to_str().unwrap()
    );
    let files = ModelFile::new("headers", &headers);
    let defs = ModelFile::new("defs", "`define ACTIVE\n");
    let guarded = ModelFile::new("guarded", &format!("`ifdef ACTIVE\n{headers}`endif\n"));
    for load in [
        format!(".va \"{}\"", files.deck_path()),
        format!(
            ".va \"{}\"\n.va \"{}\"",
            defs.deck_path(),
            guarded.deck_path()
        ),
    ] {
        let deck = format!(
            "effective declarations\n{load}\nI1 0 a 1\nI2 0 b 1\nX1 a one\nX2 b two\n.end\n"
        );
        assert_close("first header", node_voltage(&deck, "a"), 1.0);
        assert_close("second header on cache hit", node_voltage(&deck, "b"), 0.5);
    }
    let overloaded = ModelFile::new("overloaded", PARAMSETS);
    let included = ModelFile::new(
        "included",
        &format!(
            "`include \"{}\"\n",
            overloaded.0.file_name().unwrap().to_str().unwrap()
        ),
    );
    assert_close(
        "included overload",
        device_conductance("X1 b 0 rr w=2u", "", &included),
        1.0 / 200.0,
    );
}

/// Verilog-AMS LRM 2.4 section 6.4.2: the instance's values pick among
/// same-named paramsets by their ranges, then the fewest unset parameters; no
/// fit and a tie are errors.
#[test]
fn same_named_paramsets_are_selected_per_instance() {
    let source = ModelFile::new("overloads", PARAMSETS);
    assert_close(
        "range selection sees the instance temperature",
        device_conductance("X1 b 0 rr temp=70 w={TEMPER*20n}", "", &source),
        1.0 / 200.0,
    );
    assert_close(
        "wide",
        device_conductance("X1 b 0 rr w=2u", "", &source),
        1.0 / 200.0,
    );
    assert_close(
        "narrow",
        device_conductance("X1 b 0 rr w=0.5u", "", &source),
        1.0 / 100.0,
    );
    assert_close(
        "fewest unset parameters",
        device_conductance("X1 b 0 fewer w=1", "", &source),
        1.0 / 600.0,
    );
    assert_close(
        "the only one that declares l",
        device_conductance("X1 b 0 fewer w=1 l=2", "", &source),
        1.0 / 500.0,
    );
    let deck = |line: &str| {
        format!(
            "overloads\n.hdl \"{}\"\nV1 a 0 1\n{line}\n.end\n",
            source.deck_path()
        )
    };
    let message = refusal(&deck("X1 a 0 rr w=-1"));
    assert!(
        message.contains("none of the 2 paramsets named 'rr' accepts"),
        "{message}"
    );
    let message = refusal(&deck("X1 a 0 tied w=3"));
    assert!(
        message.contains("2 of the 2 paramsets named 'tied' fit this instance equally"),
        "{message}"
    );
}

#[test]
fn paramset_selection_and_construction_agree_on_instance_inputs() {
    let file = ModelFile::new(
        "temperature_overloads",
        r#"
        module base(p,n); inout p,n; electrical p,n;
            parameter real g=1; analog I(p,n)<+g*V(p,n);
        endmodule
        paramset operated base;
            parameter real product=$temperature*$mfactor from (0:1000];
            .g=0.001;
        endparamset
        paramset operated base;
            parameter real product=$temperature*$mfactor from (1000:inf);
            .g=0.002;
        endparamset
    "#,
    );
    for (card, conductance) in [
        ("X1 b 0 operated temp=27 m=3", 0.003),
        ("X1 b 0 operated temp=100 m=3", 0.006),
    ] {
        assert_close(card, device_conductance(card, "", &file), conductance);
    }
}

#[test]
fn omitted_pin_preceding_a_bound_node_alias_is_open_during_validation() {
    let file = ModelFile::new(
        "connected",
        r#"
        module connected(p,n); inout p,n; electrical p,n;
            electrical hidden; integer ok;
            parameter real pin=$port_connected(n)?1:0 from [0:0.5];
            analog initial ok=$analog_node_alias(hidden,"a");
            analog begin
                I(n)<+V(n);
                I(p)<+0.001*(1+pin)*V(p);
            end
        endmodule
    "#,
    );
    assert_close(
        "open n",
        device_conductance("X1 b connected", "", &file),
        0.001,
    );
}

#[test]
fn paramset_selection_checks_completed_defaults_ranges_and_strings() {
    let file = ModelFile::new(
        "ranges",
        r#"
        module base(p,n); inout p,n; electrical p,n;
            parameter real g=1; analog I(p,n)<+g*V(p,n);
        endmodule
        paramset ranged base;
            parameter real lim=4 from (0:inf);
            parameter real w=lim-1 from (0:lim] exclude lim-2;
            .g=0.001;
        endparamset
        paramset ranged base;
            parameter real lim=4 from (0:inf);
            parameter real w=5 from (lim:inf);
            .g=0.002;
        endparamset
        paramset speed base;
            parameter string mode="slow" from '{"slow"};
            .g=0.003;
        endparamset
        paramset speed base;
            parameter string mode="fast" from '{"fast"};
            .g=0.004;
        endparamset
    "#,
    );
    for (params, expected) in [
        ("ranged w=5 lim=4", 0.002),
        ("ranged lim=5 w=5", 0.001),
        ("ranged lim=6", 0.001),
        ("ranged lim=1", 0.002),
        ("speed mode=\"fast\"", 0.004),
        ("speed mode=\"slow\"", 0.003),
    ] {
        assert_close(
            params,
            device_conductance(&format!("X1 b 0 {params}"), "", &file),
            expected,
        );
    }
    assert_close(
        "card",
        device_conductance("X1 b 0 chosen", ".model chosen ranged w=5 lim=4", &file),
        0.002,
    );
    for (params, reason) in [
        ("ranged w=2 lim=4", "none of the 2"),
        ("ranged lim=4", "fit this instance equally"),
        ("speed mode=\"other\"", "none of the 2"),
        ("speed", "fit this instance equally"),
    ] {
        let message = refusal(&format!(
            "paramsets\n.va \"{}\"\nV1 a 0 1\nX1 a 0 {params}\n.end\n",
            file.deck_path()
        ));
        assert!(message.contains(reason), "{params}: {message}");
    }
}

/// A card names a module by the module's own name even when its source is
/// loaded under an alias, as every project module is.
#[test]
fn a_card_names_a_module_loaded_under_an_alias() {
    let source = ModelFile::new("alias", CARD_MODULE);
    let path = source.deck_path();
    let deck = |sources: &str| {
        format!(
            "alias\n{sources}\n.model myr cardres r=4k\nV1 a 0 1\nR1 a b 1k\nX1 b 0 myr\n.end\n"
        )
    };
    assert_close(
        "one alias",
        conductance_of_node_b(&deck(&format!(".hdl \"{path}\" sealed_name"))),
        1.0 / 4000.0,
    );
}

/// `.sens` differentiates what the line and the card of a Verilog-A instance
/// give. With 1 V across 1 kOhm and G = w pa0 / (r pa1 / 2) = 1 mS, the output
/// is G1 / (G1 + G) and dV/dG = -G1 / (G1 + G)^2 = -250.
#[test]
fn dc_sensitivity_covers_verilog_a_instance_and_card_parameters() {
    let source = ModelFile::new("sens", CARD_MODULE);
    let sensitivities = |model_line: &str, instance: &str| {
        let deck = format!(
            "sens\n.hdl \"{}\"\n{model_line}\nV1 a 0 1\nR1 a b 1k\n{instance}\n.end\n",
            source.deck_path()
        );
        let netlist = Netlist::parse(&deck).expect("deck parses");
        Engine::new(SimulationConfig::default())
            .run_sensitivity_dc_complete_with_abort(
                &netlist,
                rspice_core::analysis::AcSensitivityOutput::Voltage {
                    // V1 a 0 names node 1, R1 a b names node 2.
                    positive: 2,
                    negative: None,
                },
                &[],
                &NoAbort,
            )
            .expect("sensitivity runs")
    };
    let close = |what: &str,
                 result: &rspice_core::analysis::SensitivityResult,
                 row: &str,
                 expected: f64| {
        let actual = result
            .get(row)
            .unwrap_or_else(|| panic!("{what}: no row {row}: {result:?}"))
            .absolute;
        assert!(
            (actual - expected).abs() <= 1e-6 * expected.abs(),
            "{what} {row}: got {actual}, expected {expected}"
        );
    };

    let direct = sensitivities("", "X1 b 0 cardres r=1k pa=[1 2]");
    close("direct", &direct, "X1_R", 2.5e-4);
    close("direct", &direct, "X1_PA[0]", -0.25);
    close("direct", &direct, "X1_PA[1]", 0.125);

    let carded = sensitivities(".model myr cardres r=1k", "X1 b 0 myr w=1");
    close("card", &carded, "MYR:R", 2.5e-4);
    close("card", &carded, "X1_W", -0.25);
}
