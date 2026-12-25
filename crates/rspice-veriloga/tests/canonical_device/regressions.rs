//! Small two-terminal models run against the actual generated-device ABI.
use super::{generated_parts, indent, runtime_host};
use std::fmt::Write;

fn host(devices: &[(&str, &str)], main: &str) -> String {
    let mut code = include_str!("regression_host.rs").to_owned();
    for &(name, body) in devices {
        let source = format!("module dut(x,y); inout x,y; electrical x,y; {body} endmodule");
        let (state, stamp, noise) = generated_parts(&source, name);
        writeln!(
            code,
            "mod {name} {{ pub mod state {{\n{}\n}} pub mod stamp {{\n{}\n}} \
             pub mod noise {{\n{}\n}} pub use state::Instance; }}",
            indent(&state),
            indent(&stamp),
            indent(&noise)
        )
        .unwrap();
    }
    writeln!(code, "fn main() {{\n{main}\n}}").unwrap();
    code
}

#[test]
fn analytic_current_and_slope_reach_the_solver() {
    let code = host(
        &[("positive", "analog I(y)<+hypot(3.0,V(x));")],
        "check_stamp!(positive, 4.0, 5.0, 0.8);",
    );
    runtime_host::run_both("positive-receiver", &code);
}
