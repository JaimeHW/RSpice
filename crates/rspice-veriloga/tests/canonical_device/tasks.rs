use super::{generated_parts, indent, runtime_host};
use std::fmt::Write;

fn device(code: &mut String, name: &str, body: &str) {
    let src = format!("module dut(x); inout x; electrical x; {body} endmodule");
    let (state, stamp, noise) = generated_parts(&src, name);
    writeln!(code,"mod {name} {{ pub mod state {{\n{}\n}} pub mod stamp {{\n{}\n}} pub mod noise {{\n{}\n}} pub use state::Instance; }}",indent(&state),indent(&stamp),indent(&noise)).unwrap();
}

#[test]
fn generated_host_tasks_deliver_only_accepted_calls_and_resume_once() {
    let mut code = "extern crate rspice_veriloga_runtime as runtime;\n".to_string();
    device(
        &mut code,
        "control",
        r#"
        analog begin
            if (V(x)>0) $display("before %g", V(x));
            if (V(x)>1) $stop(2);
            if (V(x)>2 || V(x)<-2) $fatal(0, "too high %g", V(x));
            if (V(x)>3) $finish;
            I(x)<+V(x);
        end
    "#,
    );
    device(
        &mut code,
        "startup",
        r#"
        analog initial $fatal(1, "bad configuration");
        analog I(x)<+V(x);
    "#,
    );
    code.push_str(include_str!("task_host.rs"));
    runtime_host::run("host-tasks", &code);
}
