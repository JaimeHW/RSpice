use super::{generated_parts_selected, indent, runtime_host};
use std::fmt::Write;

fn device(code: &mut String, name: &str, body: &str) {
    let src = format!("module dut(x); inout x; electrical x; {body} endmodule");
    let (state, stamp, noise) = generated_parts_selected(&src, name, Some("dut"));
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
    device(
        &mut code,
        "file_io",
        r#"
        integer fd, other;
        string name;
        analog begin
            if (V(x)>0) begin
                name="discarded";
                if (V(x)>1) name="trace";
                fd=$fopen(name,"w");
                other=$fopen(name,"a");
                $fwrite(fd,"first");
                $fdisplay(other,"second");
                $fclose(other);
                if (V(x)>2) $fatal(0,"end"); else $stop(2);
            end
            I(x)<+V(x);
        end
    "#,
    );
    device(
        &mut code,
        "file_startup",
        r#"
        integer fd;
        analog initial begin
            fd=$fopen("startup","w");
            $fwrite(fd,"initial");
        end
        analog begin
            $fstrobe(fd,"point");
            I(x)<+V(x);
        end
    "#,
    );
    device(
        &mut code,
        "file_only",
        r#"
        analog begin
            if(V(x)>0) $fdisplay(1,"hello");
            I(x)<+V(x);
        end
    "#,
    );
    device(
        &mut code,
        "open_only",
        r#"
        integer fd;
        analog begin
            fd=$fopen("same");
            fd=$fopen("same");
            I(x)<+absdelay(V(x),0.25);
        end
    "#,
    );
    // Two modules inside another, each with strings of its own.
    device(
        &mut code,
        "file_inside",
        r#"
        integer fd; string name;
        kid #(.right(0)) a(x);
        kid #(.right(1)) b(x);
        analog begin
            name="outer";
            fd=$fopen(name,"w");
        end
        endmodule
        module kid(x); inout x; electrical x;
        parameter integer right=0;
        integer fd; string side, who;
        analog begin
            side=right ? "right" : "left";
            fd=$fopen(side,"w");
            who=$simparam$str("instance");
            fd=$fopen(who,"a");
            $fdisplay(fd,"%m");
            I(x)<+V(x);
        end
    "#,
    );
    device(
        &mut code,
        "file_monitor",
        r#"
        integer fd;
        analog initial fd=$fopen("monitor","w");
        analog begin
            if (V(x)==0) $fmonitor(fd,"%g",V(x));
            if (V(x)==2) $fclose(fd);
            I(x)<+V(x);
        end
    "#,
    );
    code.push_str(include_str!("task_host.rs"));
    code.push_str(include_str!("file_host.rs"));
    runtime_host::run("host-tasks", &code);
}
