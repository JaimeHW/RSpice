//! A Verilog-A module of the deck that has the name of a device of the RSpice
//! library.

use crate::veriloga_source_fixture::Fixture;
use rspice_core::{Engine, Netlist};

/// The output of `X1 in adj out LM317` where `line` reads a file whose module
/// LM317 is a plain 1 ohm resistor from IN to OUT, or why it does not run.
fn output(module: &str) -> Result<f64, String> {
    let fixture = Fixture::new("library-device");
    let source = "`include \"disciplines.vams\"\n\
                  module LM317(a, adj, b); inout a, adj, b; electrical a, adj, b;\n\
                  analog begin I(a, b) <+ V(a, b); I(adj) <+ 0; end endmodule";
    let path = fixture.write("regulator.vams", source);
    let path = path.display().to_string().replace('\\', "/");
    let deck = format!(
        "* a module and a device of one name\n.va \"{path}\"{module}\n\
         V1 in 0 12\nX1 in adj out LM317\nR1 out 0 1\nR2 adj 0 1k\n.op\n.end\n"
    );
    let netlist = Netlist::parse(&deck).map_err(|error| error.to_string())?;
    let result = Engine::default().run_dc_op(&netlist);
    let result = result.map_err(|error| error.to_string())?;
    Ok(result.try_voltage_named("out").expect("V(out)"))
}

/// The line that names its module runs it. Without the name the file would be
/// read after the library's device was placed, so the run stops and says what
/// to add.
#[test]
fn a_module_named_as_a_library_device_is_run_or_refused() {
    let ran = output(" module=LM317").expect("the module runs");
    assert!((ran - 6.0).abs() < 1e-6, "{ran}");
    let refused = output("").expect_err("the module is not named");
    assert!(
        refused.contains(
            "defines a module LM317, and the RSpice library has a device of that name. To run \
             the module, add module=LM317 to the line that reads the file."
        ),
        "{refused}"
    );
}
