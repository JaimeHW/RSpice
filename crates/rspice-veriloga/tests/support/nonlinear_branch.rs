// A floating branch with odd conduction and asymmetric stored charge.
macro_rules! direct {
    () => {
        "analog I(x,y)<+1e-3*($temperature/300)*(V(x,y)+V(x,y)*V(x,y)*V(x,y)/3)
                   +ddt(1e-12*(300/$temperature)*(V(x,y)+V(x,y)*V(x,y)/4));"
    };
}

pub const FORMS: &[(&str, &str)] = &[
    ("direct", direct!()),
    ("unused", concat!("real scratch; ", direct!())),
    (
        "temporaries",
        "real v,i,q; analog begin
        v=V(x,y); i=1e-3*($temperature/300)*(v+v*v*v/3);
        q=1e-12*(300/$temperature)*(v+v*v/4); I(x,y)<+i+ddt(q); end",
    ),
    (
        "function",
        "analog function real cubic; input v; real v;
        begin cubic=v+v*v*v/3; end endfunction
        analog I(x,y)<+1e-3*($temperature/300)*cubic(V(x,y))
               +ddt(1e-12*(300/$temperature)*(V(x,y)+V(x,y)*V(x,y)/4));",
    ),
];

// Equal differential voltage at two common modes, temperature change at
// fixed bias, reversed bias, and equilibrium.
pub const POINTS: [[f64; 3]; 5] = [
    [0.75, 0.25, 250.0],
    [1.75, 1.25, 250.0],
    [0.75, 0.25, 410.0],
    [-0.5, 0.25, 325.0],
    [1.0, 1.0, 300.0],
];

/// Closed-form current, differential conductance, charge and capacitance.
/// No expression evaluation or differentiation from the compiler.
pub fn expected([x, y, kelvin]: [f64; 3]) -> [f64; 4] {
    let v = x - y;
    let g = kelvin / 300_000.0;
    let c = 3e-10 / kelvin;
    [
        g * v * (1.0 + v * v / 3.0),
        g * (1.0 + v * v),
        c * v * (1.0 + v / 4.0),
        c * (1.0 + v / 2.0),
    ]
}

pub fn check(form: &str, point: [f64; 3], actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() <= 2e-12 * expected.abs() + 1e-25,
        "{form} at {point:?}: {actual:e} != {expected:e}"
    );
}
