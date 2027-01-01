use super::{generated_parts, indent, runtime_host};
use std::fmt::Write;

/// Compare the generated host to the canonical native or interpreter build
/// running this test. Apply a rejected step before changing the spacing.
fn runtime_reference(name: &str, source: &str) -> String {
    if !matches!(
        name,
        "asym"
            | "pair"
            | "fixed"
            | "limited"
            | "delayed_step"
            | "nested_widths"
            | "indexed_steps"
            | "guarded_sample"
            | "znd"
            | "zchain"
            | "selected_taps"
            | "selected_laplace"
            | "derived_laplace"
            | "sampled_delay"
            | "selected_delay"
            | "ramp_delay"
            | "continuous_mix"
    ) {
        return String::new();
    }
    let fixture = super::support::DeviceFixture::compile(source);
    let mut device = fixture.device(name, &[1, 2]);
    assert_eq!(device.is_using_native(), cfg!(feature = "native"));
    device.set_analysis_type(2);
    let mut accepted = 0.;
    let mut walk = Vec::new();
    for (time, x, commit) in [
        (0., 0., true),
        (0.5, -8., false),
        (0.25, 2., true),
        (0.5, -1., true),
        (0.75, 0.5, true),
        (1., 2., true),
        (1.25, 1., true),
    ] {
        let dt = time - accepted;
        device.set_time(time);
        device.set_timestep(dt);
        let mut g = 0.;
        let mut rhs = 0.;
        device
            .try_stamp(
                &[x, 0.],
                |r, c, v| {
                    if (r, c) == (1, 0) {
                        g += v;
                    }
                },
                |r, v| {
                    if r == 1 {
                        rhs += v;
                    }
                },
            )
            .unwrap();
        walk.push((time, dt, x, x * g - rhs, g, commit));
        if commit {
            device.advance_state();
            accepted = time;
        }
    }
    let mut ac = fixture.device(name, &[1, 2]);
    ac.set_analysis_type(1);
    let mut gain = (0., 0.);
    ac.try_stamp_small_signal_complex(&[1., 0.], std::f64::consts::TAU.recip(), |r, c, g, b| {
        if (r, c) == (1, 0) {
            gain.0 += g;
            gain.1 += b;
        }
    })
    .unwrap();
    format!(
        "pub const WALK:&[(f64,f64,f64,f64,f64,bool)]=&{walk:?};pub const AC:(f64,f64)={gain:?};"
    )
}

fn add_device(code: &mut String, name: &str, body: &str) {
    let parameters = if name.starts_with("controlled_") {
        "parameter real limit=0.125;"
    } else if name == "znd" {
        "parameter real beta=1;"
    } else if name == "delayed_step" {
        "parameter real tt=0.02;"
    } else if name == "indexed_steps" {
        "real a[0:1];"
    } else if name == "nested_widths" {
        "genvar k;"
    } else if name == "selected_delay" {
        "parameter integer enabled=1, positive=1;"
    } else if name == "derived_laplace" {
        "parameter integer row=1; parameter real taps[2:1]='{2,0.25}; parameter real pole=taps[row]; localparam integer gain=taps[2];"
    } else if matches!(name, "selected_taps" | "selected_laplace") {
        "parameter integer row=1; parameter real taps[2:1][0:1]='{'{2,0.5},'{3,0.25}}; parameter real den[1:0]='{1,-0.5};"
    } else if name == "timed_sample" {
        "parameter real tr=0;"
    } else {
        ""
    };
    let src = format!(
        "module dut(x,y); inout x,y; electrical x,y; {parameters} real aux; analog begin {body} end endmodule"
    );
    let src = if name == "instant_step" {
        format!("`default_transition 0\n{src}")
    } else {
        src
    };
    let (state, stamp, noise) = generated_parts(&src, name);
    let reference = runtime_reference(name, &src);
    writeln!(code,"mod {name} {{ {reference} pub mod state {{\n{}\n}} pub mod stamp {{\n{}\n}} pub mod noise {{\n{}\n}} pub use state::Instance; }}",indent(&state),indent(&stamp),indent(&noise)).unwrap();
}

#[test]
fn generated_filters_stamp_retry_and_resume_with_the_real_runtime() {
    let mut code = "extern crate rspice_veriloga_runtime as runtime;\n".to_string();
    for (name, body) in [
        ("controlled_rate", "I(y)<+ddt(V(x)*V(x),limit/2);"),
        ("controlled_area", "I(y)<+idt(V(x),0,0,limit/2);"),
        ("controlled_phase", "I(y)<+idtmod(V(x),0.5,1.25,0,limit/2);"),
        ("controlled_reset", "I(y)<+idt(V(x),0,V(x)<0,limit/2);"),
        ("delayed_step", "I(y)<+transition(V(x),0.25,1,0.5,tt/2);"),
        (
            "nested_widths",
            "for(k=0;k<2;k=k+1) I(y)<+transition(V(x),0,transition(1+k+abs(V(x)),0,0.25,0.25,0.125));",
        ),
        (
            "indexed_steps",
            "a[0]=0; a[1]=0; a[transition(V(x),0,0.25,0.25,0.125)>0.5]=transition(2*V(x),0,0.5,0.5,0.25); I(y)<+a[0]+2*a[1];",
        ),
        (
            "guarded_sample",
            "I(y)<+(V(x)>0 && (zi_nd(V(x),'{1},'{1},0.5,0.125,0)>0.5));",
        ),
        ("instant_step", "I(y)<+transition(V(x),0,0);"),
        ("default_step", "I(y)<+transition(V(x),0,0);"),
        ("live_step", "I(y)<+transition(1.0,V(x),0.25);"),
        ("dynamic_step", "I(y)<+ddt(transition(V(x),0.25,1));"),
        (
            "gradient_step",
            "aux=transition(V(x),0.25,1); I(y)<+aux+ddx(aux,V(x));",
        ),
        ("limited", "I(y)<+slew(V(x),2,-1);"),
        ("rate", "I(y)<+slew(V(x),1+0.25*V(x));"),
        (
            "combined",
            "aux=zi_nd(V(x),'{1},'{1},0.25,0); I(y)<+aux+idtmod(V(x),0,10); if(V(x)>0) $finish(2);",
        ),
        ("fixed", "I(y)<+absdelay(V(x,y),0.25);"),
        (
            "selected_laplace",
            "I(y)<+laplace_nd(V(x),'{taps[row][0]},'{1,taps[row][1]});",
        ),
        (
            "derived_laplace",
            "I(y)<+laplace_nd(V(x),'{gain},'{1,pole});",
        ),
        (
            "tanh_filter",
            "aux=laplace_nd(V(x),'{2},'{1,0.2})+ddt(V(x)); I(y)<+ddx(tanh(aux),V(x));",
        ),
        (
            "tanh_nested",
            "aux=4*V(x)+ddt(V(x)); I(y)<+ddx(ddx(tanh(aux),V(x)),V(x));",
        ),
        (
            "sqrt_dynamic",
            "aux=1+ddt(V(x)); I(y)<+ddx(ddx(sqrt(aux),V(x)),V(x));",
        ),
        (
            "sqrt_subnormal",
            "aux=1+1e-310*V(x)+ddt(1e100*V(x)); I(y)<+ddx(sqrt(aux),V(x));",
        ),
        ("undriven_integral", "aux=V(x)*V(x); I(y)<+idt(aux,0);"),
        ("undriven_nested", "aux=ddt(V(x)*V(x)); I(y)<+idt(aux,0);"),
        (
            "atan_dynamic",
            "aux=1+ddt(V(x)); I(y)<+ddx(ddx(atan(aux),V(x)),V(x));",
        ),
        (
            "selected_taps",
            "aux=zi_nd(V(x),'{taps[row][0],taps[row][1]},den,1,0); I(y)<+aux;",
        ),
        (
            "sampled_delay",
            "aux=zi_nd(V(x),'{1},'{1},1,0); I(y)<+absdelay(2*aux+1,0.125);",
        ),
        (
            "sampled_choice",
            "aux=zi_nd(V(x),'{1},'{1},1,0); I(y)<+absdelay(aux>0.5 ? 3.0 : 1.0,0.125);",
        ),
        (
            "timed_sample",
            "aux=zi_nd(V(x),'{1},'{1},1,tr*0.5); I(y)<+absdelay(aux,0.125);",
        ),
        (
            "selected_delay",
            "aux=zi_nd(V(x),'{1},'{1},1,0); if(enabled) aux=positive?2*aux+1:-aux; else aux=4; I(y)<+absdelay(aux,0.125);",
        ),
        (
            "ramp_delay",
            "aux=zi_nd(V(x),'{1},'{1},1,0.5); I(y)<+absdelay(aux,0.125);",
        ),
        (
            "continuous_mix",
            "aux=zi_nd(V(x),'{1},'{1},1,0); I(y)<+absdelay(aux+V(x),0.125);",
        ),
        ("moving", "I(y)<+absdelay(V(x),0.125*V(x),0.5);"),
        (
            "mixed_delay",
            "I(y)<+ddx(absdelay(V(x),0.125*V(x),0.5),V(x));",
        ),
        (
            "sub_ulp_delay",
            "I(y)<+absdelay(V(x),1e-20+V(x)*(V(x)-1),2);",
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
