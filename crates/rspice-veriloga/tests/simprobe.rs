//! `$simprobe`: what a module asks of another instance, and what it does with
//! the answer the run gives.

mod support;

use support::DeviceFixture;

fn module(declarations: &str, analog: &str) -> String {
    format!(
        "`include \"disciplines.vams\"\nmodule m(a, o); inout a, o; electrical a, o;\n\
         {declarations}\nanalog begin\n{analog}\nend\nendmodule\n"
    )
}

/// The current into `o` and its derivative with respect to `V(a)`, at
/// `V(a)` = 1.5 V.
fn stamped(device: &mut rspice_veriloga::device::VerilogADevice) -> (f64, f64) {
    let voltages = [1.5, 0.0];
    device.update_voltages(&voltages);
    let current = device.try_evaluate().expect("the module evaluates")[0];
    let mut slope = 0.0;
    device
        .try_stamp(
            &voltages,
            |row, column, value| {
                if (row, column) == (1, 0) {
                    slope += value;
                }
            },
            |_, _| {},
        )
        .expect("the module stamps");
    (current, slope)
}

fn refusal(declarations: &str, analog: &str) -> String {
    rspice_veriloga::VerilogACompiler::default()
        .compile_runtime(&module(declarations, analog), None)
        .map(|_| ())
        .expect_err("the call is refused")
        .to_string()
}

/// The value has no derivative, being that of an earlier point; the default
/// keeps the one it has.
#[test]
fn a_probe_gives_the_runs_value_or_its_default() {
    let fixture =
        DeviceFixture::compile(&module("", "I(o) <+ $simprobe(\"r1\", \"i\", 2.0 * V(a));"));
    let mut device = fixture.device("X", &[1, 2]);
    assert_eq!(stamped(&mut device), (3.0, 2.0));
    let asked = device
        .analog_probes()
        .map(|(_, probe)| (probe.instance.clone(), probe.quantity.clone()))
        .collect::<Vec<_>>();
    assert_eq!(asked, [("r1".to_owned(), "i".to_owned())]);
    device.set_analog_probe(0, 5.0);
    assert_eq!(stamped(&mut device), (5.0, 0.0));
}

/// A variable's every text is asked for, and the call reads the one the
/// variable holds.
#[test]
fn a_probe_named_by_a_variable_reads_the_name_it_holds() {
    let fixture = DeviceFixture::compile(&module(
        "string who; parameter string what = \"gm\";",
        "if (V(a) > 1) who = \"m1\"; else who = \"m2\";\nI(o) <+ $simprobe(who, what);",
    ));
    let mut device = fixture.device("X", &[1, 2]);
    let asked = device
        .analog_probes()
        .map(|(_, probe)| probe.instance.clone())
        .collect::<Vec<_>>();
    assert_eq!(asked.len(), 2);
    for (number, name) in asked.iter().enumerate() {
        device.set_analog_probe(number, if name == "m1" { 11.0 } else { 12.0 });
    }
    assert_eq!(stamped(&mut device).0, 11.0);
    device.update_voltages(&[0.0, 0.0]);
    assert_eq!(device.try_evaluate().expect("evaluates")[0], 12.0);
}

/// A name is looked up before the run starts, so the compiler must know it.
#[test]
fn a_name_only_the_run_knows_is_refused() {
    let error = refusal(
        "string who;",
        "who = $sformatf(\"r%0d\", $rtoi(V(a))); I(o) <+ $simprobe(who, \"i\", 0.0);",
    );
    assert!(
        error.contains("the instance name must be known before the run starts"),
        "{error}"
    );
    let error = refusal("", "I(o) <+ $simprobe(\"r1\");");
    assert!(
        error.contains("$simprobe") && error.contains("2..3"),
        "{error}"
    );
}
