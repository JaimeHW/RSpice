//! Shared value and Jacobian oracles for the VM, native and Wasm plans
//! (including forced postfix), and the generated Rust device ABI.
pub fn cases() -> [(&'static str, &'static str, f64, f64, f64); 18] {
    let e = 1e-307 * 708f64.exp();
    [
        // Distributing the scale must preserve both the DC offset and slope.
        ("affine", "analog I(y)<+0.5*(2.0*V(x)+2.0);", 0.25, 1.25, 1.),
        (
            "compose",
            "analog I(y)<+sqrt(pow(abs(max(V(x),0)),2));",
            -1.,
            0.,
            0.,
        ),
        (
            "axis",
            "analog I(y)<+ddx(sqrt(max(0,V(x))+V(y)*V(y)),V(x));",
            -1.,
            0.,
            0.,
        ),
        (
            "cancel",
            "analog I(y)<+sqrt(max(0,V(x))+V(x)-V(x));",
            -1.,
            0.,
            0.,
        ),
        (
            "captured",
            "real s,t; analog begin s=V(x); t=max(0,s)+s-s; s=1; I(y)<+sqrt(t); end",
            -1.,
            0.,
            0.,
        ),
        (
            "repeat",
            "analog I(y)<+sqrt(max(0,V(x))+(V(y)-V(y)));",
            -1.,
            0.,
            0.,
        ),
        (
            "guard",
            "real t,s; analog begin s=V(x); t=0; if(V(y)>-1 && s>0)t=s; s=1; I(y)<+sqrt(t); end",
            -1.,
            0.,
            0.,
        ),
        (
            "guard_name",
            "real t,__guard1; analog begin __guard1=V(x); t=max(0,__guard1+V(y)); __guard1=-1; if(V(y)<1)I(y)<+sqrt(t); end",
            4.,
            2.,
            0.25,
        ),
        (
            "axis_name",
            r"real a,\a@d0 ; analog begin a=V(x); \a@d0 =4+V(y); I(y)<+a+\a@d0 ; end",
            2.,
            6.,
            1.,
        ),
        (
            "snapshot_name",
            r"real a,\a@snap2 ; analog begin a=V(x); \a@snap2 =4+V(y); I(y)<+a+\a@snap2 ; a=7; end",
            2.,
            6.,
            1.,
        ),
        (
            "masked",
            "real t; analog begin t=0; if(V(x)>0 && V(y)>1)t=V(x); I(y)<+sqrt(t)*(V(y)-3); end",
            0.,
            0.,
            0.,
        ),
        (
            "index",
            "real t[0:1]; integer i; analog begin t[0]=V(x); t[1]=V(y); i=V(x)>-2?0:1; t[i]=max(V(x),0); I(y)<+sqrt(t[i]); end",
            -1.,
            0.,
            0.,
        ),
        (
            "copy",
            "real t[0:1]; integer i; analog begin t[0]=max(V(x),0); t[1]=V(y); i=0; I(y)<+sqrt(t[i]); i=1; t[0]=V(y); end",
            -1.,
            0.,
            0.,
        ),
        (
            "angle",
            "analog I(y)<+atan2(5e307+1.7e308*V(x),1e308-1.7e308*V(x));",
            0.,
            0.5f64.atan(),
            2.04,
        ),
        (
            "tail",
            "analog I(y)<+1e-307*exp(708.0*V(x));",
            1.,
            e,
            708. * e,
        ),
        (
            "tail_ddx",
            "analog I(y)<+ddx(1e-307*exp(708.0*V(x)),V(x));",
            1.,
            e * 708.,
            e * 708. * 708.,
        ),
        (
            "hyperbolic",
            "analog I(y)<+ddx(1e-307*cosh(-708*V(x)),V(x));",
            1.,
            e * 354.,
            e * 354. * 708.,
        ),
        (
            "bounded",
            "real s,t; analog begin s=V(x); t=s>0 && s<1 ? s : 0; s=1; I(y)<+sqrt(t); end",
            -1.,
            0.,
            0.,
        ),
    ]
}
