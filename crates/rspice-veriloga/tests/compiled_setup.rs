//! What a device computes while it is configured, held bit for bit to one
//! table of values in every build.
//!
//! Bounds, exclusions, equation tolerances, operator operands, declaration
//! initializers and `analog initial` run as compiled code where a build
//! compiles models and on the bytecode VM where it does not. The table was
//! written from the build with no compiler (`cargo test -p rspice-veriloga
//! --test compiled_setup`), so the native run (`--features native`) passing
//! is the compiled code agreeing with the interpreter.

mod support;
use support::DeviceFixture;

use rspice_veriloga::device::{
    DelayDriver, DeviceBuilder, InstanceEnvironment, VerilogADevice, VerilogAEvaluationSnapshot,
};
use rspice_veriloga::vm::VmError;

fn bits(value: f64) -> String {
    format!("{value:?} {:016x}", value.to_bits())
}

/// Hold `lines` to the table named `name`.
fn agree(name: &str, lines: &[String], table: &[&str]) {
    assert!(
        lines == table,
        "{name}, this build:\n{}\nthe table:\n{}",
        lines.join("\n"),
        table.join("\n")
    );
}

/// The answer to resolving `model`'s parameters with `set` applied.
fn resolve(fixture: &DeviceFixture, set: &[(&str, f64)]) -> String {
    let mut device = fixture.device("X", &[1, 0]);
    for (name, value) in set {
        assert!(device.set_parameter(name, *value), "{name}");
    }
    match device.try_resolve_parameter_defaults() {
        Ok(()) => "ok".into(),
        Err(error) => error.to_string(),
    }
}

#[test]
fn parameter_defaults_use_the_configured_device_context() {
    let fixture = DeviceFixture::compile(
        "module setup(p,n); inout p,n; electrical p,n;
         parameter real g=2;
         parameter real a=$temperature+g;
         parameter real b=$vt(g);
         parameter real c=$vt;
         parameter real d=$mfactor+g;
         parameter real e=$port_connected(n)?g:1;
         analog I(p,n)<+(a+b+c+d+e)*V(p,n); endmodule",
    );
    let mut device = fixture.device("X", &[1, 0]);
    assert_eq!(device.parameter_state("d"), Some((3.0, false)));
    assert_eq!(device.parameter_state("e"), Some((2.0, false)));
    device.try_set_temperature(360.0).unwrap();
    assert_eq!(device.parameter_state("a"), Some((362.0, false)));
    device.try_set_thermal_voltage_per_kelvin(0.125).unwrap();
    assert_eq!(device.parameter_state("c"), Some((45.0, false)));
    device.try_set_multiplicity(5.0).unwrap();
    assert_eq!(device.parameter_state("d"), Some((7.0, false)));
    device.try_set_terminals_unconnected(&[1]).unwrap();
    assert_eq!(device.parameter_state("e"), Some((1.0, false)));
    assert!(device.set_parameter("g", 3.0));
    device.try_resolve_parameter_defaults().unwrap();
    for (name, expected) in [
        ("a", 363.0),
        ("b", 0.375),
        ("c", 45.0),
        ("d", 8.0),
        ("e", 1.0),
    ] {
        assert_eq!(
            device.parameter_state(name),
            Some((expected, false)),
            "{name}"
        );
    }
}

#[test]
fn constructor_rejects_mixing_parameter_names_within_one_override() {
    let fixture = DeviceFixture::compile(
        "module setup(p,n); inout p,n; electrical p,n;
         parameter real gain=1;
         aliasparam a=gain;
         aliasparam b=gain;
         parameter real scaled=2*gain;
         analog I(p,n)<+scaled*V(p,n); endmodule",
    );
    let build = |parameters: &[(&str, f64)]| {
        VerilogADevice::try_new_with_parameters_and_control(
            "X",
            fixture.model.clone(),
            Some(&fixture.canonical_ir),
            &[1, 0],
            parameters,
            &rspice_veriloga::NoPipelineControl,
        )
    };
    for (first, second, value) in [("gain", "a", 7.0), ("A", "gain", 7.0), ("a", "b", 2.0)] {
        let Err(VmError::ParameterValue(error)) = build(&[(first, 2.0), (second, value)]) else {
            panic!("accepted conflicting overrides {first} and {second}");
        };
        assert!(error.contains(&format!(
            "parameter 'gain' is set twice, as '{first}' and as '{second}'"
        )));
    }
    let mut device = build(&[("a", 2.0), ("A", 3.0)]).unwrap();
    assert_eq!(device.parameter_state("gain"), Some((3.0, true)));
    assert_eq!(device.parameter_state("scaled"), Some((6.0, false)));
    assert!(device.try_set_parameter("b", 5.0).unwrap());
    device.try_resolve_parameter_defaults().unwrap();
    assert_eq!(device.parameter_state("scaled"), Some((10.0, false)));
}

#[test]
fn validate_only_the_complete_instance_and_roll_back_failed_updates() {
    let fixture = DeviceFixture::compile(
        "module setup(p,n); inout p,n; electrical p,n;
         parameter real t=$temperature from [330:450];
         parameter real scaled=t*$mfactor from [700:1100];
         parameter real vt=$vt from [40:50];
         parameter real connected=$port_connected(n)?1:0 from [0:0.5];
         parameter real given_t=$temperature;
         analog I(p,n)<+(t-$temperature)+(scaled-t*$mfactor)+(vt-$vt)+connected; endmodule",
    );
    let build = |environment| {
        VerilogADevice::try_new_with_environment_and_control(
            "X",
            fixture.model.clone(),
            Some(&fixture.canonical_ir),
            &[1, 0],
            &[("given_t", 999.0)],
            environment,
            &rspice_veriloga::NoPipelineControl,
        )
    };
    let environment = InstanceEnvironment {
        temperature: 360.0,
        thermal_voltage_per_kelvin: 0.125,
        multiplicity: 3.0,
        unconnected_terminals: &[1],
        ..Default::default()
    };
    assert!(matches!(
        build(InstanceEnvironment {
            multiplicity: 4.0,
            ..environment
        }),
        Err(VmError::ParameterValue(_))
    ));
    let mut device = build(environment).unwrap();
    assert!(device.try_set_temperature(370.0).is_err());
    assert!(device.try_set_thermal_voltage_per_kelvin(0.25).is_err());
    assert!(device.try_set_multiplicity(4.0).is_err());
    assert_eq!(device.parameter_state("t"), Some((360.0, false)));
    assert_eq!(device.parameter_state("scaled"), Some((1080.0, false)));
    assert_eq!(device.parameter_state("vt"), Some((45.0, false)));
    assert_eq!(device.multiplicity(), 3.0);
    assert_eq!(device.try_evaluate().unwrap(), [0.0]);
    device.try_set_multiplicity(2.0).unwrap();
    device.try_set_temperature(370.0).unwrap();
    assert_eq!(device.parameter_state("given_t"), Some((999.0, true)));
    assert_eq!(device.parameter_state("scaled"), Some((740.0, false)));
    assert_eq!(device.try_evaluate().unwrap(), [0.0]);
}

#[test]
fn builder_installs_temperature_before_validation_and_disconnection_is_atomic() {
    let fixture = DeviceFixture::compile(
        "module setup(p,n); inout p,n; electrical p,n;
         parameter real t=$temperature from [330:450];
         parameter real connected=$port_connected(n)?1:0 from [0.5:1];
         analog I(p,n)<+connected+$port_connected(n); endmodule",
    );
    let mut device = DeviceBuilder::new(fixture.model, "X")
        .canonical_ir(fixture.canonical_ir)
        .nodes(&[1, 0])
        .temperature(360.0)
        .try_build()
        .unwrap();
    assert_eq!(device.parameter_state("t"), Some((360.0, false)));
    assert!(matches!(
        device.try_set_terminals_unconnected(&[1, 2]),
        Err(VmError::InvalidRuntimeConfiguration(_))
    ));
    assert_eq!(device.try_evaluate().unwrap(), [2.0]);
    assert!(matches!(
        device.try_set_terminals_unconnected(&[1]),
        Err(VmError::ParameterValue(_))
    ));
    assert_eq!(device.try_evaluate().unwrap(), [2.0]);
}

const BOUNDS: &[&str] = &[
    "inside: ok",
    "on the lower bound: ok",
    "one ulp under it: parameter value error: parameter 'r' value 0.36839030602521583 violates range [computed lower-bound expression=0.3683903060252159:computed upper-bound expression=9.486832980505138)",
    "over the upper bound: parameter value error: parameter 'r' value 9.5 violates range [computed lower-bound expression=0.3683903060252159:computed upper-bound expression=9.486832980505138)",
    "a bound that fails: parameter value error: parameter 'r' has invalid range metadata: computed upper-bound expression evaluated to non-finite value NaN",
    "a bound that overflows: parameter value error: parameter 'r' has invalid range metadata: computed lower-bound expression evaluated to non-finite value inf",
    "integer bounds: ok",
    "over a remainder: parameter value error: parameter 'r' value 3.5 violates range [computed lower-bound expression=0.5:computed upper-bound expression=3]",
    "a bound dividing by zero: parameter value error: parameter 'r' has invalid range metadata: computed upper-bound expression evaluation failed: invalid runtime operation: Verilog-AMS integer operation failed: signed 32-bit integer modulus by zero",
    "off the exclusion: ok",
    "on the exclusion: parameter value error: parameter 'r' value 0.30000000000000004 is explicitly excluded",
    "inside the interval: ok",
    "inside the excluded one: parameter value error: parameter 'r' value 1.2 is explicitly excluded",
    "outside the interval: parameter value error: parameter 'r' value 2.5 violates range from [0.2:2] exclude (1.1:1.3)",
    "an empty interval: parameter value error: parameter 'r' has invalid range metadata: range is empty for lower bound -11 and upper bound -13",
];
const TOLERANCES: &[&str] = &[
    r#"2e-9: ok ["2:2.9814239699997196e-14 3d20c8af4c8b0323"]"#,
    r#"0.007: ok ["2:0.00019522067285795096 3f299684cf9442bc"]"#,
    r#"0.0: ok ["2:0.0 0000000000000000"]"#,
    r#"-1.0: invalid runtime configuration: indirect equation absolute tolerance must be finite and non-negative, got NaN ["2:0.0 0000000000000000"]"#,
    r#"1e250: invalid runtime configuration: indirect equation absolute tolerance must be finite and non-negative, got inf ["2:0.0 0000000000000000"]"#,
    "remainder by 4: Ok(())",
    r#"remainder by 0: Err("invalid runtime operation: Verilog-AMS integer operation failed: signed 32-bit integer modulus by zero")"#,
];
const INITIAL: &[&str] = &[
    "k=0.3 count=5 analysis=0: 23.778932007238197 4037c7681688e54c",
    "k=0.3 count=5 analysis=2: 46.97935309694382 40477d5b71394e15",
    "k=-2 count=9 analysis=0: 1.149803512029139 3ff265985e0fdb86",
    "k=-2 count=9 analysis=2: 2.241606188385444 4001eecf39ad037a",
    "k=0.7 count=0 analysis=0: 1.4383947910503405 3ff703aa41a4c478",
    "k=0.7 count=0 analysis=2: 2.0137527074704766 40001c2a61268987",
    r#"failing: Err("invalid runtime operation: event-state variable 0 contains an invalid numeric value")"#,
    "remainder by 4: Ok(())",
    r#"remainder by 0: Err("invalid runtime operation: Verilog-AMS integer operation failed: signed 32-bit integer modulus by zero")"#,
];
const WRAPS: &[&str] = &[
    r#"both: [Some(("2.6997176151520064 400599058c8c1a96", "-0.09999999999999999 bfb9999999999999"))]"#,
    r#"both, k=1.7: [Some(("10.9478947834544 4025e552770df8a7", "-0.5666666666666667 bfe2222222222222"))]"#,
    r#"guarded: [Some(("2.0 4000000000000000", "1.0 3ff0000000000000"))]"#,
    r#"guarded, k=1.7: [Some(("3.0 4008000000000000", "0.0 0000000000000000"))]"#,
    "a moving modulus: [None]",
    "a moving modulus, k=1.7: [None]",
    r#"several, some moving: [None, Some(("1.5 3ff8000000000000", "0.3 3fd3333333333333")), None, Some(("0.5477225575051661 3fe186f174f88472", "0.0 0000000000000000"))]"#,
    r#"several, some moving, k=1.7: [None, Some(("8.5 4021000000000000", "1.7 3ffb333333333333")), None, Some(("1.3038404810405297 3ff4dc87d61451da", "0.0 0000000000000000"))]"#,
    "a modulus that fails: [None]",
    r#"a modulus that fails, k=1.7: [Some(("2.0 4000000000000000", "0.0 0000000000000000"))]"#,
];
const DELAYS: &[&str] = &[
    "constant: ..........*.*.................... 0 3ff0000000000000 4000000000000000",
    "guarded: ..........*.*.................... 0 3ff0000000000000 4000000000000000",
    "varying: ................................. 0 3fec000000000000 3ffc000000000000 4000000000000000",
    "read from the solution:  invalid runtime operation: absdelay site 0 cannot certify the moving delay trajectory. Use an instance constant or affine time or inline PWL control. ",
];

#[test]
fn computed_bounds_answer_as_the_interpreter_does() {
    let mut lines = Vec::new();
    let bounds = DeviceFixture::compile(
        "module bounds(p,n); inout p,n; electrical p,n;
        parameter real k=0.1;
        parameter real r=1 from [exp(k)/3:sqrt(k)*30);
        analog I(p,n)<+V(p,n)*r; endmodule",
    );
    let excluded = DeviceFixture::compile(
        "module excluded(p,n); inout p,n; electrical p,n;
        parameter real k=0.1;
        parameter real r=1 exclude k*3;
        analog I(p,n)<+V(p,n)*r; endmodule",
    );
    let interval = DeviceFixture::compile(
        "module interval(p,n); inout p,n; electrical p,n;
        parameter real k=0.1;
        parameter real r=1 from [k*2:k*20] exclude (k*11:k*13);
        analog I(p,n)<+V(p,n)*r; endmodule",
    );
    let refused = DeviceFixture::compile(
        "module refused(p,n); inout p,n; electrical p,n;
        parameter integer m=4;
        parameter real r=1 from [m/8.0:7%m];
        analog I(p,n)<+V(p,n)*r; endmodule",
    );
    let lower = 0.1_f64.exp() / 3.0;
    let below = f64::from_bits(lower.to_bits() - 1);
    for (label, fixture, set) in [
        ("inside", &bounds, vec![]),
        ("on the lower bound", &bounds, vec![("r", lower)]),
        ("one ulp under it", &bounds, vec![("r", below)]),
        ("over the upper bound", &bounds, vec![("r", 9.5)]),
        ("a bound that fails", &bounds, vec![("k", -1.0)]),
        ("a bound that overflows", &bounds, vec![("k", 1e3)]),
        ("integer bounds", &refused, vec![]),
        ("over a remainder", &refused, vec![("r", 3.5)]),
        ("a bound dividing by zero", &refused, vec![("m", 0.0)]),
        ("off the exclusion", &excluded, vec![]),
        ("on the exclusion", &excluded, vec![("r", 0.1 * 3.0)]),
        ("inside the interval", &interval, vec![]),
        ("inside the excluded one", &interval, vec![("r", 1.2)]),
        ("outside the interval", &interval, vec![("r", 2.5)]),
        ("an empty interval", &interval, vec![("k", -1.0)]),
    ] {
        lines.push(format!("{label}: {}", resolve(fixture, &set)));
    }
    agree("BOUNDS", &lines, BOUNDS);
}

#[test]
fn a_computed_equation_tolerance_has_the_interpreters_bits() {
    let mut lines = Vec::new();
    let fixture = DeviceFixture::compile(
        "module tolerance(p,n); inout p,n; electrical p,n;
        parameter real k=2e-9;
        analog V(p,n): ddt(V(p,n),sqrt(k)*k/3)==I(p,n); endmodule",
    );
    let mut device = fixture.device("X", &[1, 0]);
    device.set_branch_current_indices(&[2]);
    for k in [2e-9, 7e-3, 0.0, -1.0, 1e250] {
        assert!(device.set_parameter("k", k));
        let resolved = device.try_resolve_parameter_defaults();
        let mut tolerances = Vec::new();
        device.visit_equation_abstols(1e-12, |row, value| {
            tolerances.push(format!("{row}:{}", bits(value)));
        });
        lines.push(format!(
            "{k:?}: {} {tolerances:?}",
            resolved.map_or_else(|error| error.to_string(), |()| "ok".into())
        ));
    }
    let refused = DeviceFixture::compile(
        "module refused(p,n); inout p,n; electrical p,n;
        parameter integer m=4;
        analog V(p,n): ddt(V(p,n),1e-9*(7%m))==I(p,n); endmodule",
    );
    let mut device = refused.device("X", &[1, 0]);
    device.set_branch_current_indices(&[2]);
    for m in [4.0, 0.0] {
        assert!(device.set_parameter("m", m));
        let resolved = device.try_resolve_parameter_defaults();
        lines.push(format!(
            "remainder by {m}: {:?}",
            resolved.map_err(|error| error.to_string())
        ));
    }
    agree("TOLERANCES", &lines, TOLERANCES);
}

#[test]
fn analog_initial_reads_what_the_declarations_left() {
    let mut lines = Vec::new();
    let fixture = DeviceFixture::compile(
        r#"module initial_block(p,n); inout p,n; electrical p,n;
        parameter real k=0.3; parameter integer count=5;
        real seed=exp(k)/7; real scale=seed*3; integer step=count/2;
        real total; real table_[0:3]; integer i;
        analog initial begin
            total=seed; i=0;
            while (i<count) begin total=total+sin(total)*scale; i=i+1; end
            if (analysis("tran")) total=total*2;
            for (i=0;i<4;i=i+1) table_[i]=total*(i+step);
        end
        analog I(p,n)<+V(p,n)*(total+scale+table_[1]+table_[3]*step);
        endmodule"#,
    );
    let mut device = fixture.device("X", &[1, 0]);
    for (k, count) in [(0.3, 5.0), (-2.0, 9.0), (0.7, 0.0)] {
        device.try_set_parameter("k", k).unwrap();
        device.try_set_parameter("count", count).unwrap();
        for analysis in [0, 2] {
            device.try_begin_analysis(analysis).unwrap();
            device.update_voltages(&[1.0]);
            let current = device.try_evaluate().unwrap()[0];
            lines.push(format!(
                "k={k} count={count} analysis={analysis}: {}",
                bits(current)
            ));
        }
    }
    let failing = DeviceFixture::compile(
        "module failing(p,n); inout p,n; electrical p,n; parameter real k=1;
        real scale; analog initial scale=ln(k); analog I(p,n)<+scale*V(p,n); endmodule",
    );
    let mut device = failing.device("X", &[1, 0]);
    device.try_set_parameter("k", -1.0).unwrap();
    lines.push(format!(
        "failing: {:?}",
        device
            .try_begin_analysis(0)
            .map_err(|error| error.to_string())
    ));
    let dividing = DeviceFixture::compile(
        "module dividing(p,n); inout p,n; electrical p,n; parameter integer m=4;
        integer left; analog initial left=7%m; analog I(p,n)<+left*V(p,n); endmodule",
    );
    let mut device = dividing.device("X", &[1, 0]);
    for m in [4.0, 0.0] {
        device.try_set_parameter("m", m).unwrap();
        lines.push(format!(
            "remainder by {m}: {:?}",
            device
                .try_begin_analysis(0)
                .map_err(|error| error.to_string())
        ));
    }
    agree("INITIAL", &lines, INITIAL);
}

#[test]
fn idtmod_wraps_come_from_the_parameters_alone() {
    let mut lines = Vec::new();
    let wraps = |body: &str, k: f64| {
        let fixture = DeviceFixture::compile(&format!(
            "module phase(p,n); inout p,n; electrical p,n;
            parameter real k=0.3; real q, x;
            analog begin {body} I(p,n)<+q; end endmodule"
        ));
        let mut device: VerilogADevice = fixture.device("X", &[1, 0]);
        device.try_set_parameter("k", k).unwrap();
        device.try_resolve_parameter_defaults().unwrap();
        device
            .idtmod_wraps()
            .into_iter()
            .map(|(_, wrap)| wrap.map(|(modulus, offset)| (bits(modulus), bits(offset))))
            .collect::<Vec<_>>()
    };
    for (label, body) in [
        ("both", "q=idtmod(V(p,n),0,exp(k)*2,-k/3);"),
        ("guarded", "q=idtmod(V(p,n),0,k<1 ? 2 : 3,k<1 ? 1 : 0);"),
        ("a moving modulus", "x=V(p,n)+2; q=idtmod(V(p,n),0,x,k);"),
        (
            "several, some moving",
            "x=V(p,n)+2; q=idtmod(V(p,n),0,x,k)+idtmod(V(p,n),0,k*5,k)
                +idtmod(V(p,n),0,2,x)+idtmod(V(p,n),0,sqrt(k),0);",
        ),
        (
            "a modulus that fails",
            "q=idtmod(V(p,n),0,2+ln(k-0.5)*0,0);",
        ),
    ] {
        lines.push(format!("{label}: {:?}", wraps(body, 0.3)));
        lines.push(format!("{label}, k=1.7: {:?}", wraps(body, 1.7)));
    }
    agree("WRAPS", &lines, WRAPS);
}

#[test]
fn delay_bounds_plan_the_same_arrivals() {
    let mut lines = Vec::new();
    for (label, call) in [
        ("constant", "absdelay(V(p,n),k*2,k*3)"),
        (
            "guarded",
            "absdelay(V(p,n), k>0.5 ? k*2 : k, k<1 ? k*3 : k*4)",
        ),
        ("varying", "absdelay(V(p,n),k+$abstime/8,k*3)"),
        (
            "read from the solution",
            "absdelay(V(p,n),k*(1+V(p,n)*0),k*3)",
        ),
    ] {
        let fixture = DeviceFixture::compile(&format!(
            "module delayed(p,n); inout p,n; electrical p,n; parameter real k=0.75;
            analog I(p,n)<+{call}; endmodule"
        ));
        let mut device = fixture.device("X", &[1, 0]);
        device.try_set_parameter("k", 0.75).unwrap();
        device.try_begin_analysis(2).unwrap();
        let points = [(0.0, 0.0), (1.0, 0.0), (1.5, 2.0), (4.0, 2.0)];
        let (source, ground) = (DelayDriver::pwl(&points, 1e-9), DelayDriver::Constant(0.0));
        device.plan_delay_inputs(16.0, |node| if node == 1 { &source } else { &ground });
        let (mut currents, mut arrivals) = (Vec::new(), String::new());
        for step in 0..=32 {
            let time = f64::from(step) * 0.25;
            let input = points
                .windows(2)
                .find(|pair| time < pair[1].0)
                .map_or(2.0, |pair| {
                    let (from, to) = (pair[0], pair[1]);
                    from.1 + (to.1 - from.1) * (time - from.0) / (to.0 - from.0)
                });
            device.set_time(time);
            device.set_timestep(if step == 0 { 0.0 } else { 0.25 });
            device.update_voltages(&[input]);
            let answer = (|| {
                let current = device.try_evaluate()?[0];
                let arrives = device.delay_arrives_at(time)?;
                // As the engine marks a corner of the source, or of an input
                // that has just arrived.
                let source = points.iter().any(|point| point.0 == time);
                device.stage_delay_corners(source, arrives)?;
                device.try_advance_state()?;
                Ok::<_, VmError>((current, arrives))
            })();
            match answer {
                Ok((current, arrives)) => {
                    currents.push(current.to_bits());
                    arrivals.push(if arrives { '*' } else { '.' });
                }
                Err(error) => {
                    arrivals.push_str(&format!(" {error}"));
                    break;
                }
            }
        }
        currents.dedup();
        let currents: Vec<_> = currents.iter().map(|bits| format!("{bits:x}")).collect();
        lines.push(format!("{label}: {arrivals} {}", currents.join(" ")));
    }
    agree("DELAYS", &lines, DELAYS);
}

#[test]
fn parameter_faults_require_an_executed_operand() {
    for expr in [
        "1 ? 3 : missing",
        "0 && missing",
        "0 ? 7 : 1/0",
        "1 && (3%0)",
    ] {
        let source = format!(
            "module invalid(x); inout x; electrical x; parameter real a={expr};
             analog I(x)<+a*V(x); endmodule"
        );
        assert!(
            rspice_veriloga::VerilogACompiler::default()
                .compile(&source)
                .is_err(),
            "{expr}"
        );
    }
    for kind in ["parameter", "localparam"] {
        for (expr, expected) in [
            ("0 && (1/0)", 0.),
            ("1 || (1/0)", 1.),
            ("1 ? 7 : 1/0", 7.),
            ("0 ? 3%0 : 5", 5.),
            ("1 ? 3 : $rtoi(1e20)", 3.),
            ("abs(0 ? 1/0 : -3)", 3.),
        ] {
            let fixture = DeviceFixture::compile(&format!(
                "module lazy(x); inout x; electrical x; {kind} real a={expr};
                 analog I(x)<+a*V(x); endmodule"
            ));
            let mut d = fixture.device("X", &[1]);
            d.try_resolve_parameter_defaults().unwrap();
            let mut slope = 0.;
            d.try_stamp(&[1.], |_, _, g| slope += g, |_, _| {}).unwrap();
            assert_eq!(slope, expected, "{kind} {expr}");
        }
    }
    for expr in [
        "p ? 1/0 : 2",
        "p && (1/0)",
        "!p || (1/0)",
        "p ? $rtoi(1e20) : 2",
    ] {
        let fixture = DeviceFixture::compile(&format!(
            "module guarded(x); inout x; electrical x; parameter integer p=0;
             parameter real a={expr}; analog I(x)<+a*V(x); endmodule"
        ));
        let mut d = fixture.device("X", &[1]);
        for p in [0., 1., 0.] {
            assert!(d.try_set_parameter("p", p).unwrap());
            assert_eq!(
                d.try_resolve_parameter_defaults().is_err(),
                p == 1.,
                "{expr} at {p}"
            );
        }
    }
}

#[test]
fn guarded_delay_keeps_only_accepted_corners_across_rejection_and_restore() {
    let fixture = DeviceFixture::compile(
        "module guarded(p,en); inout p,en; electrical p,en;
         analog I(p)<+absdelay(V(en)>0.5 ? V(p) : 0, V(en)>0.5 ? 0.5 : 0.25, 1);
         endmodule",
    );
    let points = [(0., 0.), (0.25, 0.), (0.5, 1.), (0.75, 0.), (2., 0.)];
    let source = DelayDriver::pwl(&points, 1e-9);
    let enable = DelayDriver::Constant(1.);
    let instance = || {
        let mut device = fixture.device("X", &[1, 2]);
        device.try_begin_analysis(2).unwrap();
        device.plan_delay_inputs(2., |node| if node == 1 { &source } else { &enable });
        device
    };
    let mut live = instance();
    let mut resumed = instance();
    for step in 0..=6 {
        let time = f64::from(step) * 0.25;
        let evaluate = |device: &mut VerilogADevice, input: f64| {
            device.set_time(time);
            device.set_timestep(if step == 0 { 0. } else { 0.25 });
            device.update_voltages(&[input, 1.]);
            let current = device.try_evaluate().unwrap()[0];
            let arrives = device.delay_arrives_at(time).unwrap();
            device
                .stage_delay_corners((1..=3).contains(&step), arrives)
                .unwrap();
            (current, arrives)
        };
        if step == 2 {
            let accepted = live.checkpoint_state().unwrap();
            let mut snapshot = VerilogAEvaluationSnapshot::default();
            live.capture_evaluation_state(&mut snapshot);
            evaluate(&mut live, 42.);
            live.set_time(accepted.accepted.time);
            live.restore_evaluation_state(&snapshot).unwrap();
            assert_eq!(live.checkpoint_state().unwrap(), accepted);
        }
        let input = if step == 2 { 1. } else { 0. };
        let expected = (if step == 4 { 1. } else { 0. }, (3..=5).contains(&step));
        assert_eq!(evaluate(&mut live, input), expected, "live at {time}");
        live.try_advance_state().unwrap();
        if step == 2 {
            let saved = live.checkpoint_state().unwrap();
            resumed.validate_checkpoint_state(&saved).unwrap();
            resumed.apply_validated_checkpoint_state(&saved);
        } else if step > 2 {
            assert_eq!(evaluate(&mut resumed, input), expected, "resumed at {time}");
            resumed.try_advance_state().unwrap();
            assert_eq!(
                live.checkpoint_state().unwrap(),
                resumed.checkpoint_state().unwrap()
            );
        }
    }
}

#[test]
fn parameter_programs_short_circuit_before_checked_arithmetic() {
    for (expr, expected) in [
        ("(p!=0 && 1/p>0) ? 1 : 2", 2.),
        ("(p==0 || 1/p>0) ? 1 : 2", 1.),
        ("(p!=0 && 1/p>0 && 2/p>0) ? 1 : 2", 2.),
        ("(p==0 || (1/p>0 && 2/p>0)) ? 1 : 2", 1.),
        ("p!=0 ? (1/p>0 ? 1 : 2) : 2", 2.),
    ] {
        let fixture = DeviceFixture::compile(&format!(
            "module controls(x,y); inout x,y; electrical x,y;
             parameter integer p=0;
             parameter real a={expr};
             parameter real b=1.0 from [0:({expr})] exclude (3.0+({expr}));
             analog I(y)<+a*b*V(x); endmodule"
        ));
        let mut device = fixture.device("X", &[1, 2]);
        for (p, g) in [(0., expected), (1., 1.), (0., expected)] {
            assert!(device.try_set_parameter("p", p).unwrap());
            device.try_resolve_parameter_defaults().unwrap();
            let mut slope = 0.;
            device
                .try_stamp(
                    &[1., 0.],
                    |r, c, v| {
                        if (r, c) == (1, 0) {
                            slope += v
                        }
                    },
                    |_, _| {},
                )
                .unwrap();
            assert_eq!(slope, g, "{expr} at {p}");
        }
    }

    for declaration in [
        "parameter real a=(p==0 && 1/p>0)?1:2;",
        "parameter real a=1 from [0:((p!=0 || 1/p>0)?1:2)];",
        "parameter real a=1 exclude ((p==0 && 1/p>0)?3:4);",
    ] {
        let fixture = DeviceFixture::compile(&format!(
            "module checked(x,y); inout x,y; electrical x,y;
             parameter integer p=1; {declaration} analog I(y)<+a*V(x); endmodule"
        ));
        let error = resolve(&fixture, &[("p", 0.)]);
        assert!(error.contains("division by zero"), "{declaration}: {error}");
    }
}
