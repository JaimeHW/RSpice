//! Compare source forms against electrical answers independent of any backend.
mod support;

use support::DeviceFixture;

fn fixture(declarations: &str, body: &str) -> DeviceFixture {
    DeviceFixture::compile(&format!(
        "module probe(p,n); inout p,n; electrical p,n;
         {declarations}
         analog begin {body} end endmodule"
    ))
}

fn gain(declarations: &str, body: &str, expected: f64) {
    let mut device = fixture(declarations, body).device("X", &[1, 0]);
    assert_eq!(device.is_using_native(), cfg!(feature = "native"));
    let mut g = 0.0;
    let mut rhs = 0.0;
    device.update_voltages(&[1.0]);
    device
        .try_stamp(
            &[1.0],
            |r, c, value| {
                if (r, c) == (0, 0) {
                    g += value;
                }
            },
            |r, value| {
                if r == 0 {
                    rhs += value;
                }
            },
        )
        .unwrap();
    assert_eq!((g, rhs), (expected, 0.0), "{declarations} {body}");
}

fn check_loop(bound: &str, expected: f64) {
    gain(
        "integer i; real y;",
        &format!("y=0; for(i=0;i<({bound});i=i+1) y=y+1; I(p,n)<+y*V(p,n);"),
        expected,
    );
}

#[test]
fn separate_integer_and_real_bounds_have_different_trip_counts() {
    check_loop("3/2", 1.0);
    check_loop("3.0/2", 2.0);
    check_loop("(1 ? 3 : 3)/2", 1.0);
}
