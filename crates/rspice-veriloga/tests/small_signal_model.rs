//! The small-signal admittance measured once from the compiled model.
//!
//! Each operator's response is held to its closed form at five frequencies,
//! and every module below to the complex evaluator that answered `.ac` and
//! `.noise` before the measurement existed. Every assertion holds on the
//! interpreter and on the native route.

mod support;

use num_complex::Complex64;
use rspice_veriloga::device::VerilogADevice;
use std::collections::BTreeMap;
use std::f64::consts::TAU;
use support::DeviceFixture;

const FREQUENCIES: [f64; 5] = [0.01, 0.3, 1.0, 3.0, 50.0];

type Admittance = BTreeMap<(usize, usize), Complex64>;

fn module(ports: &str, declarations: &str, body: &str) -> String {
    format!(
        "`include \"disciplines.vams\"
         module dut({ports}); inout {ports}; electrical {ports}; {declarations}
         analog begin {body} end endmodule"
    )
}

struct Fixture {
    source: String,
    nodes: &'static [usize],
    internal: &'static [usize],
    branches: &'static [usize],
    bias: &'static [f64],
}

impl Fixture {
    fn two_terminal(body: &str) -> Self {
        Self {
            source: module("a, b", "real x, y, q;", body),
            nodes: &[1, 2],
            internal: &[],
            branches: &[],
            bias: &[0.25, -0.5],
        }
    }

    fn device(&self) -> VerilogADevice {
        let fixture = DeviceFixture::compile(&self.source);
        let mut device = fixture
            .try_device("X1", self.nodes)
            .unwrap_or_else(|error| panic!("{}: {error}", self.source));
        if !self.internal.is_empty() {
            device.set_internal_node_indices(self.internal);
        }
        if !self.branches.is_empty() {
            device.set_branch_current_indices(self.branches);
        }
        device.update_all_voltages(self.bias);
        device.try_evaluate().expect("operating point");
        device.set_analysis_type(1);
        device
    }

    fn measured(&self, frequencies: &[f64]) -> Vec<Admittance> {
        let mut device = self.device();
        let model = device
            .try_small_signal_model(self.bias)
            .unwrap_or_else(|error| panic!("{}: {error}", self.source));
        frequencies
            .iter()
            .map(|&frequency| {
                let mut admittance = Admittance::new();
                model
                    .stamp(frequency, |row, col, re, im| {
                        *admittance.entry((row, col)).or_default() += Complex64::new(re, im);
                    })
                    .unwrap_or_else(|error| panic!("{} at {frequency} Hz: {error}", self.source));
                admittance
            })
            .collect()
    }

    fn evaluated(&self, frequencies: &[f64]) -> Vec<Admittance> {
        let mut device = self.device();
        frequencies
            .iter()
            .map(|&frequency| {
                let mut admittance = Admittance::new();
                device
                    .try_stamp_small_signal_complex(self.bias, frequency, |row, col, re, im| {
                        *admittance.entry((row, col)).or_default() += Complex64::new(re, im);
                    })
                    .unwrap_or_else(|error| panic!("{} at {frequency} Hz: {error}", self.source));
                admittance
            })
            .collect()
    }
}

fn assert_close(label: &str, frequency: f64, got: &Admittance, want: &Admittance, tolerance: f64) {
    let scale = want
        .values()
        .chain(got.values())
        .map(|value| value.norm())
        .fold(0.0, f64::max)
        .max(f64::MIN_POSITIVE);
    for key in want.keys().chain(got.keys()) {
        let g = got.get(key).copied().unwrap_or_default();
        let w = want.get(key).copied().unwrap_or_default();
        assert!(
            (g - w).norm() <= tolerance * scale,
            "{label} at {frequency} Hz, entry {key:?}: measured {g}, expected {w}"
        );
    }
}

/// `I(a,b) <+ f(V(a,b))` with `f` linear and transfer `h`: the admittance is
/// `h` on the diagonal and `-h` off it.
fn branch_admittance(h: Complex64) -> Admittance {
    BTreeMap::from([((0, 0), h), ((0, 1), -h), ((1, 0), -h), ((1, 1), h)])
}

fn jw(frequency: f64) -> Complex64 {
    Complex64::new(0.0, TAU * frequency)
}

#[test]
fn each_operator_meets_its_closed_form() {
    let rational = |numerator: &[f64], denominator: &[f64], s: Complex64| {
        let polynomial = |coefficients: &[f64]| {
            coefficients
                .iter()
                .rev()
                .fold(Complex64::default(), |sum, &c| sum * s + c)
        };
        polynomial(numerator) / polynomial(denominator)
    };
    type Closed = Box<dyn Fn(f64) -> Complex64>;
    let cases: Vec<(&str, Closed)> = vec![
        (
            "I(a,b) <+ 0.5*V(a,b) + 1e-3*ddt(V(a,b));",
            Box::new(|f| 0.5 + 1e-3 * jw(f)),
        ),
        (
            "I(a,b) <+ 0.5*V(a,b) + 2*idt(V(a,b), 0.5);",
            Box::new(|f| 0.5 + 2.0 / jw(f)),
        ),
        (
            "I(a,b) <+ V(a,b) + 0.01*ddt(ddt(V(a,b)));",
            Box::new(|f| 1.0 + 0.01 * jw(f) * jw(f)),
        ),
        (
            "I(a,b) <+ V(a,b) + 0.25*ddt(idt(V(a,b), 0.0));",
            Box::new(|_| Complex64::new(1.25, 0.0)),
        ),
        (
            "I(a,b) <+ laplace_nd(V(a,b), '{1.0, 0.5}, '{1.0, 0.25, 0.01});",
            Box::new(move |f| rational(&[1.0, 0.5], &[1.0, 0.25, 0.01], jw(f))),
        ),
        (
            "I(a,b) <+ laplace_np(V(a,b), '{1.0, 0.5}, '{-4.0, 0.0});",
            // n(s)/(1 - s/p), the pole normalized at DC.
            Box::new(move |f| rational(&[1.0, 0.5], &[1.0, 0.25], jw(f))),
        ),
        (
            "I(a,b) <+ laplace_zd(V(a,b), '{-2.0, 0.0}, '{1.0, 0.25});",
            Box::new(move |f| rational(&[1.0, 0.5], &[1.0, 0.25], jw(f))),
        ),
        (
            "I(a,b) <+ laplace_zp(V(a,b), '{-2.0, 0.0}, '{-4.0, 0.0});",
            Box::new(move |f| rational(&[1.0, 0.5], &[1.0, 0.25], jw(f))),
        ),
        (
            "I(a,b) <+ V(a,b) + laplace_nd(laplace_nd(V(a,b), '{1.0}, '{1.0, 0.1}), '{2.0}, '{1.0, 0.05});",
            Box::new(move |f| {
                1.0 + rational(&[1.0], &[1.0, 0.1], jw(f)) * rational(&[2.0], &[1.0, 0.05], jw(f))
            }),
        ),
        (
            "I(a,b) <+ V(a,b) + absdelay(V(a,b), 1e-3);",
            Box::new(|f| 1.0 + Complex64::from_polar(1.0, -TAU * f * 1e-3)),
        ),
        (
            "I(a,b) <+ V(a,b) + absdelay(V(a,b), 2e-3, 5e-3);",
            Box::new(|f| 1.0 + Complex64::from_polar(1.0, -TAU * f * 2e-3)),
        ),
        (
            "I(a,b) <+ V(a,b) + zi_nd(V(a,b), '{1.0, 0.5}, '{1.0, -0.25}, 0.125);",
            Box::new(move |f| {
                let z_inverse = Complex64::from_polar(1.0, -TAU * f * 0.125);
                1.0 + rational(&[1.0, 0.5], &[1.0, -0.25], z_inverse)
            }),
        ),
        (
            "I(a,b) <+ V(a,b) + 3*slew(V(a,b), 1e6, -1e6);",
            Box::new(|_| Complex64::new(4.0, 0.0)),
        ),
    ];
    for (body, closed) in cases {
        let fixture = Fixture::two_terminal(body);
        for (frequency, admittance) in FREQUENCIES.iter().zip(fixture.measured(&FREQUENCIES)) {
            assert_close(
                body,
                *frequency,
                &admittance,
                &branch_admittance(closed(*frequency)),
                1e-12,
            );
        }
    }
}

#[test]
fn every_module_matches_the_complex_evaluator() {
    let bodies = [
        "I(a,b) <+ V(a,b) + 3*transition(V(a,b), 0, 1e-9);",
        "I(a,b) <+ V(a,b)/2 + idt(V(a,b), 0.5);",
        "I(a,b) <+ V(a,b) + idtmod(V(a,b), 0.0, 1.0);",
        "I(a,b) <+ V(a,b) + idtmod(V(a,b), 0.0, 1.0 + V(a,b)*V(a,b), -0.5);",
        "I(a,b) <+ V(a,b) + slew(V(a,b), 1e6, -1e6);",
        "I(a,b) <+ V(a,b) + 1e-15*ddt(V(a,b));",
        "I(a,b) <+ 1e9*V(a,b) + 1e-3*ddt(V(a,b));",
        // `ddt` of a `laplace` operand directly is interpreter-only: the
        // native JIT refuses it when it builds the device.
        "y = laplace_nd(V(a,b), '{1.0}, '{1.0, 0.1}); I(a,b) <+ V(a,b) + ddt(y);",
        "I(a,b) <+ V(a,b) + laplace_nd(ddt(V(a,b)), '{1.0}, '{1.0, 0.1});",
        "I(a,b) <+ V(a,b) + 0.25*idt(ddt(V(a,b)), 0.0);",
        "y = laplace_nd(V(a,b)*V(a,b), '{1.0, 0.5}, '{1.0, 0.25}); I(a,b) <+ y;",
        "q = idt(V(a,b)*V(a,b), 0.0); I(a,b) <+ V(a,b) + q/2;",
        "x = ddt(ddt(V(a,b))); I(a,b) <+ V(a,b) + 0.01*x;",
        "x = ddt(V(a,b)); I(a,b) <+ V(a,b) + 0.01*ddt(x);",
        "y = laplace_nd(V(a), '{1.0}, '{1.0, 0.1}); I(a,b) <+ y; I(b) <+ 3*y*V(b);",
        "I(a,b) <+ V(b)*laplace_nd(V(a), '{1.0, 0.2}, '{1.0, 0.1});",
        "I(a,b) <+ V(a,b)*V(a,b) + ddt(1e-3*V(a,b)*V(a,b)) + 1e-3*ddt(V(a)*V(b));",
        "I(a,b) <+ V(a,b) + ddt((V(a,b) > 0 ? 1e-3 : 1e-2)*V(a,b)*V(a,b));",
        "I(a,b) <+ V(a,b) + absdelay(V(a,b)*V(a,b), 1e-3) + zi_zp(V(a), '{0.5, 0.0}, '{0.25, 0.0}, 0.125);",
        "x = absdelay(V(a,b), 1e-3); I(a,b) <+ V(a,b) + ddt(1e-3*x);",
    ];
    for body in bodies {
        compare(body, &Fixture::two_terminal(body));
    }
    compare(
        "laplace on an internal node",
        &Fixture {
            source: module(
                "a, b",
                "electrical x;",
                "I(x) <+ V(x) - laplace_nd(V(a,b), '{1.0}, '{1.0, 0.1}); I(a,b) <+ V(x)/2 + ddt(1e-3*V(x));",
            ),
            nodes: &[1, 2],
            internal: &[3],
            branches: &[],
            bias: &[0.25, -0.5, 0.75],
        },
    );
    compare(
        "laplace driving a potential contribution",
        &Fixture {
            source: module(
                "i, o",
                "",
                "V(o) <+ laplace_nd(V(i), '{2.0}, '{1.0, 0.1}) + 0.5*idt(I(o), 0.0);",
            ),
            nodes: &[1, 2],
            internal: &[],
            branches: &[3],
            bias: &[0.25, 0.5, 1e-3],
        },
    );
}

fn compare(label: &str, fixture: &Fixture) {
    let frequencies = [0.0, 0.01, 0.3, 1.0, 3.0, 50.0, 1e9];
    let integral = fixture.source.contains("idt");
    let frequencies = if integral {
        &frequencies[1..]
    } else {
        &frequencies[..]
    };
    let measured = fixture.measured(frequencies);
    let evaluated = fixture.evaluated(frequencies);
    for ((frequency, got), want) in frequencies.iter().zip(&measured).zip(&evaluated) {
        assert_close(label, *frequency, got, want, 1e-12);
    }
}

#[test]
fn an_integral_is_refused_at_dc_only_where_a_signal_reaches_it() {
    let fixture = Fixture::two_terminal("I(a,b) <+ V(a,b) + idt(V(a,b), 0.5);");
    let model = fixture
        .device()
        .try_small_signal_model(fixture.bias)
        .unwrap();
    let error = model.stamp(0.0, |_, _, _, _| {}).unwrap_err();
    assert!(error.to_string().contains("zero frequency"), "{error}");

    let fixture = Fixture::two_terminal("I(a,b) <+ V(a,b) + idt(1.0, 0.5);");
    let admittance = &fixture.measured(&[0.0])[0];
    assert_close(
        "idt of a constant",
        0.0,
        admittance,
        &branch_admittance(1.0.into()),
        0.0,
    );
}

#[test]
fn a_linearization_needs_a_small_signal_analysis() {
    let fixture = Fixture::two_terminal("I(a,b) <+ ddt(V(a,b));");
    let mut device = fixture.device();
    device.set_analysis_type(0);
    assert!(device.try_small_signal_model(fixture.bias).is_err());
}
