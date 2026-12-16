use super::{generated_parts, indent, runtime_host};
use std::fmt::Write;
fn add_device(code: &mut String, name: &str, body: &str) {
    let parameters = if name == "znd" {
        "parameter real beta=1;"
    } else {
        ""
    };
    let src = format!(
        "module dut(x,y); inout x,y; electrical x,y; {parameters} real aux; analog begin {body} end endmodule"
    );
    let (state, stamp, noise) = generated_parts(&src, name);
    writeln!(code,"mod {name} {{ pub mod state {{\n{}\n}} pub mod stamp {{\n{}\n}} pub mod noise {{\n{}\n}} pub use state::Instance; }}",indent(&state),indent(&stamp),indent(&noise)).unwrap();
}

#[test]
fn generated_filters_stamp_retry_and_resume_with_the_real_runtime() {
    let mut code = "extern crate rspice_veriloga_runtime as runtime;\n".to_string();
    for (name, body) in [
        ("limited", "I(y)<+slew(V(x),2,-1);"),
        ("rate", "I(y)<+slew(V(x),1+0.25*V(x));"),
        (
            "combined",
            "aux=zi_nd(V(x),'{1},'{1},0.25,0); I(y)<+aux+idtmod(V(x),0,10); if(V(x)>0) $finish(2);",
        ),
        ("fixed", "I(y)<+absdelay(V(x,y),0.25);"),
        ("moving", "I(y)<+absdelay(V(x),0.125*V(x),0.5);"),
        (
            "mixed_delay",
            "I(y)<+ddx(absdelay(V(x),0.125*V(x),0.5),V(x));",
        ),
        ("delay_cap", "I(y)<+ddt(absdelay(V(x),0.25));"),
        ("asym", "I(y)<+laplace_nd(V(x),'{2},'{1,3});"),
        ("cancel", "I(y)<+laplace_nd(V(x),'{0,2},'{0,1,3});"),
        (
            "pair",
            "aux=laplace_zp(V(x),,'{-1,0}); I(y)<+laplace_nd(aux,'{1},'{1,1});",
        ),
        ("feed", "I(y)<+2*V(x)+3*laplace_np(V(x,y),'{1},'{-1,0});"),
        ("cap", "I(y)<+ddt(laplace_zd(V(x),,'{1,1}));"),
        ("origin", "I(y)<+laplace_nd(V(x),'{2},'{0,1},1e-4);"),
        ("tol", "I(y)<+laplace_nd(V(x),'{2},'{1,3},1e-4);"),
        ("znd", "aux=zi_nd(V(x,y),'{beta},'{1,-0.5},1,0); I(y)<+aux;"),
        ("znp", "aux=zi_np(V(x),'{1},'{0.5,0},1,0); I(y)<+aux;"),
        ("zzp", "aux=zi_zp(V(x),'{0,0},'{0.5,0},1,0); I(y)<+aux;"),
        ("zzd", "aux=zi_zd(V(x),'{0,0},'{1,-0.5},1,0); I(y)<+aux;"),
        ("zramp", "I(y)<+zi_nd(V(x),'{1},'{1},1,0.5,0.25);"),
        (
            "zchain",
            "aux=zi_nd(V(x),'{1},'{1,-0.5},1,0); I(y)<+laplace_nd(aux,'{1},'{1,1});",
        ),
    ] {
        add_device(&mut code, name, body);
    }
    code.push_str(include_str!("filter_host.rs"));
    runtime_host::run("filter-histories", &code);
}
