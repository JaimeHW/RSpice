//! A TXL line's operating point is its exact RLGC DC two-port, and its
//! small-signal load the exact RLGC line at every frequency.
//!
//! At DC a uniform RLGC line is its RG line: with `theta = len*sqrt(R*G)`,
//! `A = cosh(theta)`, `B = R*len*sinh(theta)/theta` and
//! `C = G*len*sinh(theta)/theta`, and port currents entering the line,
//! `V1 = A*V2 - B*I2` and `I1 = C*V2 - A*I2`. ngspice-46's TXL operating
//! point keeps only the series `R*len` (`txlload.c`'s MODEDC load), while its
//! transient settles to the RLGC DC: on the native line below it gives
//! 0.856816 / 0.286369 at the operating point and settles to
//! 0.689896 / 0.109566. Every deck here drives the line from 1 V through
//! 50 Ω into a 100 Ω load.

use num_complex::Complex64;
use rspice_core::Netlist;
use rspice_core::engine::{Engine, SimulationConfig};

const SOURCE: f64 = 50.0;
const LOAD: f64 = 100.0;

/// Per-unit-length R, L, G, C and the length of a TXL card.
#[derive(Clone, Copy)]
struct Line {
    r: f64,
    l: f64,
    g: f64,
    c: f64,
    len: f64,
}

/// A line TXL's own transient runtime takes.
const NATIVE: Line = Line {
    r: 12.45,
    l: 8.972e-9,
    g: 1.0e-3,
    c: 0.468e-12,
    len: 16.0,
};

/// A distortionless line (`R/L = G/C`), on which TXL's fit has no real
/// roots, as in ngspice, so it runs as a lossy delay line.
const DISTORTIONLESS: Line = Line {
    r: 8.634694098727673,
    l: 1.6678204759907602e-7,
    g: 3.453877639491069e-3,
    c: 6.67128190396304e-11,
    len: 1.0,
};

/// A long, lossy line. At 0 Hz it is a 200 kΩ series resistor; at 1 GHz
/// `Re(theta)` is near 1000, where `cosh(theta)` overflows.
const LONG_LOSSY: Line = Line {
    r: 100.0,
    l: 500.0e-9,
    g: 0.0,
    c: 50.0e-12,
    len: 2000.0,
};

/// The native line, long: `theta = len*sqrt(R*G)` is near 1100 at DC,
/// where `cosh(theta)` overflows, and its far end is `e^{-theta}` below its
/// near end, zero in f64.
const LONG_CONDUCTIVE: Line = Line {
    len: 1.0e4,
    ..NATIVE
};

impl Line {
    /// The closed-form `(V(q1), V(q2))` of the terminated line at `omega`
    /// (at 0 Hz only with G > 0, where `Z0` is finite), from the load's reflection `Gamma = (RL - Z0)/(RL + Z0)` and the
    /// line's transfer `H = e^{-theta}`, `theta = len*sqrt((R + jwL)(G +
    /// jwC))`: the input impedance is `Z0*(1 + Gamma*H^2)/(1 - Gamma*H^2)`
    /// and `V(q2) = V(q1)*(1 + Gamma)*H/(1 + Gamma*H^2)`. Only `H` depends on
    /// the length, and it decays, so a line of any length stays finite.
    fn exact_ac(self, omega: f64) -> (Complex64, Complex64) {
        let series = Complex64::new(self.r, omega * self.l);
        let shunt = Complex64::new(self.g, omega * self.c);
        let z0 = (series / shunt).sqrt();
        let h = (-(series * shunt).sqrt() * self.len).exp();
        let gamma = (LOAD - z0) / (LOAD + z0);
        let reflected = gamma * h * h;
        let input = z0 * (1.0 + reflected) / (1.0 - reflected);
        let v1 = input / (input + SOURCE);
        (v1, v1 * (1.0 + gamma) * h / (1.0 + reflected))
    }

    /// The closed-form `(V(q1), V(q2))` of the terminated line at DC.
    fn exact_dc(self) -> (f64, f64) {
        let theta = self.len * (self.r * self.g).sqrt();
        let a = theta.cosh();
        let sinhc = if theta == 0.0 {
            1.0
        } else {
            theta.sinh() / theta
        };
        let b = self.r * self.len * sinhc;
        let c = self.g * self.len * sinhc;
        // The load sets I2 = -V2/RL, so V1 = (A + B/RL)*V2 and
        // I1 = (C + A/RL)*V2; the source sets 1 = V1 + RS*I1.
        let v2 = 1.0 / ((a + b / LOAD) + SOURCE * (c + a / LOAD));
        ((a + b / LOAD) * v2, v2)
    }

    /// Time of flight, `len*sqrt(L*C)`.
    fn delay(self) -> f64 {
        self.len * (self.l * self.c).sqrt()
    }

    fn deck(self, source: &str, analysis: &str) -> String {
        let Line { r, l, g, c, len } = self;
        format!(
            "* terminated TXL line\n\
             vin in 0 {source}\n\
             rs in q1 {SOURCE}\n\
             y1 q1 0 q2 0 ymod\n\
             rl q2 0 {LOAD}\n\
             .model ymod txl r={r:e} l={l:e} g={g:e} c={c:e} length={len:e}\n\
             {analysis}\n\
             .end\n"
        )
    }
}

fn engine() -> Engine {
    Engine::new(SimulationConfig::default())
}

fn node(names: &[String], name: &str) -> usize {
    names
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("node {name} missing from {names:?}"))
}

/// The operating point of a two-port as small as this one is a linear solve
/// of six unknowns whose entries span 1e-3 to 2e2: its condition number is
/// below 1e5, so its rounding stays below 1e5 times a few units of
/// `f64::EPSILON`, under 1e-10 relative. cosh and sinh add a few ulps.
const DC_TOLERANCE: f64 = 1.0e-10;

fn operating_point(line: Line) -> (f64, f64) {
    let netlist = Netlist::parse(&line.deck("dc 1", ".op")).expect("TXL deck parses");
    let result = engine()
        .run_dc_op(&netlist)
        .expect("TXL operating point solves");
    let names = result.node_names.to_vec();
    (
        result.node_voltages[node(&names, "q1")],
        result.node_voltages[node(&names, "q2")],
    )
}

#[test]
fn txl_operating_point_includes_the_line_conductance() {
    for (label, line) in [("native", NATIVE), ("distortionless", DISTORTIONLESS)] {
        let (q1, q2) = operating_point(line);
        let (want1, want2) = line.exact_dc();
        for (port, got, want) in [("q1", q1, want1), ("q2", q2, want2)] {
            assert!(
                (got - want).abs() <= DC_TOLERANCE * want.abs(),
                "{label} V({port}) {got:.15e} against the RLGC DC {want:.15e}"
            );
        }
    }
}

/// The largest relative distance of V(q1) and V(q2) from the exact DC over a
/// transient of twenty delays from the line's operating point, at the step
/// `step`.
fn transient_drift(line: Line, step: f64) -> f64 {
    let (want1, want2) = line.exact_dc();
    let netlist = Netlist::parse(&line.deck("dc 1", "")).expect("TXL deck parses");
    let result = engine()
        .run_tran(&netlist, 20.0 * line.delay(), step)
        .expect("TXL transient solves");
    let names = result.node_names.to_vec();
    let (q1, q2) = (node(&names, "q1"), node(&names, "q2"));
    (0..result.time.len())
        .flat_map(|index| {
            [
                (result.voltages[q1][index] - want1).abs() / want1,
                (result.voltages[q2][index] - want2).abs() / want2,
            ]
        })
        .fold(0.0, f64::max)
}

/// A transient started from the operating point of a line in steady state
/// stays there. The distortionless line runs as an exact lossy delay line,
/// so it stays to rounding: a few units of `f64::EPSILON` per step over its
/// 400 steps, under 1e-12. TXL's own runtime convolves by the trapezoidal
/// rule, whose steady state sits off the exact one at second order in the
/// step, so halving the step quarters its drift; a jump away from the
/// operating point, as ngspice's TXL makes at its first step (0.8568 to
/// 0.6957 on the native line), would not shrink with the step at all.
#[test]
fn txl_transient_starts_from_its_operating_point_without_a_jump() {
    let exact = transient_drift(DISTORTIONLESS, 0.05 * DISTORTIONLESS.delay());
    assert!(exact <= 1.0e-12, "distortionless drift {exact:e}");
    let coarse = transient_drift(NATIVE, 0.01 * NATIVE.delay());
    let fine = transient_drift(NATIVE, 0.005 * NATIVE.delay());
    // Second order: a quarter, less the next order's share.
    assert!(
        fine <= coarse / 3.0,
        "native drift {coarse:e} at the step, {fine:e} at half of it"
    );
}

#[test]
fn txl_dispersive_lines_are_passive_and_keep_their_dc_state() {
    // Invert the RLGC two-port in exact_ac with s replacing jω, driven by
    // (1 - exp(-2 ns s))/(2 ns s²). Euler-accelerated Bromwich inversion
    // at four delays gives these voltages independently of either runtime.
    for (r, g, want1, want2) in [
        (500.0, 0.0, 0.907582626, 0.125399121),
        (500.0, 4e-5, 0.907074219, 0.124915005),
        (0.1, 0.2, 0.096426624, 0.077418307),
        (0.1, 0.004, 0.588798129, 0.587710917),
    ] {
        let line = Line {
            r,
            l: 250e-9,
            g,
            c: 100e-12,
            len: 1.0,
        };
        let drift = transient_drift(line, 0.2 * line.delay());
        assert!(drift < 1e-4, "R={r} G={g} relative drift {drift:e}");
        let netlist = Netlist::parse(&line.deck("pwl(0 0 2n 1)", "")).unwrap();
        let result = engine()
            .run_tran(&netlist, 4.0 * line.delay(), line.delay() / 100.0)
            .unwrap();
        for (port, want) in [("q1", want1), ("q2", want2)] {
            let samples = &result.voltages[node(&result.node_names, port)];
            let got = samples[result.time.len() - 1];
            assert!(
                (got - want).abs() < 2e-4,
                "R={r} G={g} {port} {got} vs {want}"
            );
        }
    }
}

/// TXL's recurrence reads the far end's history one delay back, so no step
/// may span the delay: like ngspice, RSpice caps the step at 0.9 of it,
/// whatever the analysis allows. Without the cap a slow ramp took 1.95 ns
/// steps on this 1.04 ns line, 25 mV off the exact response.
#[test]
fn txl_transient_steps_stay_within_the_line_delay() {
    let netlist = Netlist::parse(&NATIVE.deck("pwl(0 0 1u 1)", "")).expect("TXL deck parses");
    let result = engine()
        .run_tran(&netlist, 2.0e-6, 1.0e-6)
        .expect("TXL transient solves");
    let cap = 0.9 * NATIVE.delay();
    for pair in result.time.windows(2) {
        // The slack covers the rounding of the two times themselves.
        assert!(
            pair[1] - pair[0] <= cap * (1.0 + 1.0e-9),
            "a {:e} s step from {:e} s spans more than 0.9 of the delay",
            pair[1] - pair[0],
            pair[0]
        );
    }
    assert!(
        result.time.len() as f64 >= 2.0e-6 / cap,
        "the run covers its span"
    );
}

/// A line ngspice builds, whatever its length: the DC two-port's rows are
/// stamped divided by `cosh(theta)`, so they stay finite where `cosh`
/// overflows, and the operating point is the closed form's. The bound is
/// normwise, against the near end: the far end is zero.
#[test]
fn a_long_conductive_txl_line_has_its_exact_operating_point() {
    let (got1, got2) = operating_point(LONG_CONDUCTIVE);
    let (want1, want2) = LONG_CONDUCTIVE.exact_ac(0.0);
    for (port, got, want) in [("q1", got1, want1), ("q2", got2, want2)] {
        assert!(
            want.im == 0.0 && (got - want.re).abs() <= DC_TOLERANCE * want1.re,
            "V({port}) {got} against the closed form {want:.15e}"
        );
    }
}

/// The AC solve has the operating point's six unknowns, with the line's
/// wave rows `Y0*V1 - I1 = H*(Y0*V2 + I2)` in place of its DC two-port. At
/// these frequencies the entries span 1e-6 (`Y0` of the long line at 1 Hz) to
/// 2e5 (its DC `R*len`), and every node voltage is bounded by the 1 V source,
/// so the solve's normwise error stays under its condition number, below
/// 1e5, times a few units of `f64::EPSILON`. `H = e^{-theta}` carries
/// `|theta|*EPSILON` relative, under 1e-12 for `|theta|` below 1500.
const AC_TOLERANCE: f64 = 1.0e-10;

/// A TXL card's small-signal load is its exact RLGC line at every frequency,
/// whichever runtime its transient uses, and its operating point's DC
/// two-port at 0 Hz. ngspice's TXL AC is its DC load at every frequency (it
/// runs TXLload under MODEDC).
#[test]
fn txl_ac_is_the_exact_rlgc_line() {
    for (line, frequencies) in [
        (NATIVE, &[0.0, 1.0e3, 1.0e6, 1.0e8, 1.0e9, 1.0e10][..]),
        (LONG_LOSSY, &[0.0, 1.0, 1.0e3, 1.0e6, 1.0e9][..]),
        (LONG_CONDUCTIVE, &[0.0, 1.0e6, 1.0e9][..]),
    ] {
        let netlist = Netlist::parse(&line.deck("dc 1 ac 1", "")).expect("TXL deck parses");
        let results = engine()
            .run_ac(&netlist, frequencies)
            .expect("TXL AC solves");
        for (&frequency, result) in frequencies.iter().zip(&results) {
            // Without G the line's `Z0` is infinite at 0 Hz: its DC closed
            // form, where `A = 1`.
            let (want1, want2) = if frequency == 0.0 && line.g == 0.0 {
                let (v1, v2) = line.exact_dc();
                (Complex64::new(v1, 0.0), Complex64::new(v2, 0.0))
            } else {
                line.exact_ac(2.0 * std::f64::consts::PI * frequency)
            };
            let names = result.node_names.to_vec();
            for (port, want) in [("q1", want1), ("q2", want2)] {
                let got = result.voltages[node(&names, port)];
                assert!(
                    got.is_finite() && (got - want).norm() <= AC_TOLERANCE,
                    "line len={} at {frequency} Hz: V({port}) {got} against {want:.15e}",
                    line.len
                );
            }
        }
    }
}
