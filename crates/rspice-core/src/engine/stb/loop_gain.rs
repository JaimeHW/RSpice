//! Tian's return ratio using both port-voltage and port-current complements.
//!
//! Recover `1-v1` from the opposite voltage-probe terminal and `1-i2` from
//! the injection node's other KCL terms. Subtracting rounded responses from
//! unity discards the return difference of a high-gain feedback loop.
//!
//! The solved system is named only by its rows: the `.STB` sweep reads them
//! from its AC matrix, and the periodic loop gain from the sideband-zero rows
//! of the lifted periodic system, so both read one formula.
use super::*;
use rspice_veriloga_runtime::arithmetic::{ArithmeticError, ScaledValue};

type WideComplex = [ScaledValue; 2];

fn arithmetic(error: ArithmeticError) -> SimulationError {
    SimulationError::Circuit(format!("STB return-ratio arithmetic: {error:?}"))
}

fn sum(
    terms: impl Iterator<Item = [ScaledValue; 3]> + Clone,
) -> Result<ScaledValue, SimulationError> {
    let one = ScaledValue::new(1.0);
    ScaledValue::sum_triple_products_ratio(terms, [[one; 3]].into_iter()).map_err(arithmetic)
}

/// `p + q - 2*p*q + sign*2*b*c`, retaining products, cancellation and exponents.
fn combination(
    p: WideComplex,
    q: WideComplex,
    b: WideComplex,
    c: WideComplex,
    sign: f64,
) -> Result<WideComplex, SimulationError> {
    let one = ScaledValue::new(1.0);
    let two = ScaledValue::new(2.0);
    let signed_two = ScaledValue::new(2.0 * sign);
    Ok([
        sum([
            [p[0], one, one],
            [q[0], one, one],
            [two.negated(), p[0], q[0]],
            [two, p[1], q[1]],
            [signed_two, b[0], c[0]],
            [signed_two.negated(), b[1], c[1]],
        ]
        .into_iter())?,
        sum([
            [p[1], one, one],
            [q[1], one, one],
            [two.negated(), p[0], q[1]],
            [two.negated(), p[1], q[0]],
            [signed_two, b[0], c[1]],
            [signed_two, b[1], c[0]],
        ]
        .into_iter())?,
    ])
}

fn wide(value: Complex64) -> WideComplex {
    [ScaledValue::new(value.re), ScaledValue::new(value.im)]
}

fn magnitude(value: WideComplex) -> f64 {
    value[0].binary64().hypot(value[1].binary64())
}

/// The loop gain at one probe. `kcl_row` is every `(column, coefficient)`
/// of the solved system's row at the probe's + terminal, the row the unit
/// current is injected into.
pub(in crate::engine) fn extract(
    kcl_row: impl Iterator<Item = (usize, Complex64)> + Clone,
    voltage_solution: &[Complex64],
    current_solution: &[Complex64],
    probe: &ProbeRows,
    abort: &dyn AbortSignal,
) -> Result<Complex64, SimulationError> {
    let terms = probe_terms(
        kcl_row,
        voltage_solution,
        current_solution,
        probe.positive,
        probe.negative,
        probe.branch,
        abort,
    )?;
    return_ratio(terms)
}

/// One probe, as the solved system sees it: its + and - terminal rows and
/// its branch row.
pub(in crate::engine) struct ProbeRows {
    pub positive: usize,
    pub negative: usize,
    pub branch: usize,
}

/// The loop gain of a differential or common-mode loop broken by two probes.
///
/// Both experiments drive the two probes together, the second with `sign`
/// (-1 in opposite phase for the differential loop, +1 in phase for the
/// common-mode loop). Each of Tian's six quantities is then read as the mode
/// quantity `(q1 + sign*q2)/2`, which for a symmetric circuit is the half
/// circuit's own quantity under a unit injection, and the return ratio
/// follows from those exactly as it does for one probe. Each probe comes
/// with the KCL row at its own + terminal.
pub(in crate::engine) fn extract_pair<R>(
    probes: [(R, &ProbeRows); 2],
    voltage_solution: &[Complex64],
    current_solution: &[Complex64],
    sign: f64,
    abort: &dyn AbortSignal,
) -> Result<Complex64, SimulationError>
where
    R: Iterator<Item = (usize, Complex64)> + Clone,
{
    let [first, second] = probes.map(|(kcl_row, probe)| {
        probe_terms(
            kcl_row,
            voltage_solution,
            current_solution,
            probe.positive,
            probe.negative,
            probe.branch,
            abort,
        )
    });
    return_ratio(mode_terms(first?, second?, sign)?)
}

/// Each of Tian's six quantities as the mode quantity `(q1 + sign*q2)/2` of
/// a pair's two probes.
fn mode_terms(
    first: [WideComplex; 6],
    second: [WideComplex; 6],
    sign: f64,
) -> Result<[WideComplex; 6], SimulationError> {
    let one = ScaledValue::new(1.0);
    let half = ScaledValue::new(0.5);
    let signed_half = ScaledValue::new(0.5 * sign);
    let mut mode = [[ScaledValue::new(0.0); 2]; 6];
    for (index, quantity) in mode.iter_mut().enumerate() {
        for part in 0..2 {
            quantity[part] = sum([
                [half, first[index][part], one],
                [signed_half, second[index][part], one],
            ]
            .into_iter())?;
        }
    }
    Ok(mode)
}

/// One probe's responses to Tian's two injections, read off its own
/// unknowns: its + terminal, its - terminal and its branch current, under
/// the voltage injection and under the current injection.
pub(in crate::engine) struct ProbeResponses {
    pub voltage: [Complex64; 3],
    pub current: [Complex64; 3],
}

impl ProbeResponses {
    /// Tian's six quantities when the probe is driven with `drive`. With no
    /// row of a solved system to recover `1 - i2` from, `e` is the drive
    /// less the probe current.
    fn terms(&self, drive: f64) -> [WideComplex; 6] {
        let [positive, negative, branch] = self.voltage;
        let [c, _, d] = self.current;
        [
            wide(positive),
            wide(-negative),
            wide(branch),
            wide(c),
            wide(d),
            wide(Complex64::new(drive, 0.0) - d),
        ]
    }
}

/// The loop gain from a probe's responses where the solved system has no
/// row at hand, as around an event orbit, whose system is the period's
/// recurrence: one probe, or a pair whose second probe is driven with `sign`
/// as [`extract_pair`] drives it. The responses come from a read whose own
/// discretization error is far above the rounding `1 - i2` adds.
pub(in crate::engine) fn extract_responses(
    first: &ProbeResponses,
    second: Option<(&ProbeResponses, f64)>,
) -> Result<Complex64, SimulationError> {
    match second {
        None => return_ratio(first.terms(1.0)),
        Some((second, sign)) => {
            return_ratio(mode_terms(first.terms(1.0), second.terms(sign), sign)?)
        }
    }
}

/// Tian's six quantities at one probe: `a = v1`, `x = 1 - v1`, `b = i1`,
/// `c = v2`, `d = i2` and `e = 1 - i2`, each complement recovered without
/// subtracting from unity. Under a pair's injection the probe's own unit is
/// its drive, so `x` and `e` are the drive less the response.
fn probe_terms(
    kcl_row: impl Iterator<Item = (usize, Complex64)> + Clone,
    voltage_solution: &[Complex64],
    current_solution: &[Complex64],
    positive: usize,
    negative: usize,
    branch: usize,
    abort: &dyn AbortSignal,
) -> Result<[WideComplex; 6], SimulationError> {
    let a = wide(voltage_solution[positive]);
    let x = wide(-voltage_solution[negative]); // 1 - a, from the voltage constraint
    let b = wide(voltage_solution[branch]);
    let c = wide(current_solution[positive]);
    let d = wide(current_solution[branch]);
    let one = ScaledValue::new(1.0);
    // The unit current injection is at the positive probe terminal: KCL says
    // 1-i2 equals every other row term, including dependent branch currents.
    // Subtract only the probe's unit coefficient: a CCCS may also stamp the
    // same branch column, so excluding the entire column would drop physics.
    let cancelled = std::cell::Cell::new(false);
    let row = kcl_row.take_while(|_| {
        if cancelled.get() {
            return false;
        }
        if abort.is_aborted() {
            cancelled.set(true);
            false
        } else {
            true
        }
    });
    let e = [
        sum(row.clone().flat_map(|(column, coefficient)| {
            let v = wide(current_solution[column]);
            let g = wide(coefficient);
            let probe = ScaledValue::new(if column == branch { -1.0 } else { 0.0 });
            [
                [g[0], v[0], one],
                [g[1].negated(), v[1], one],
                [probe, v[0], one],
            ]
        }))?,
        sum(row.flat_map(|(column, coefficient)| {
            let v = wide(current_solution[column]);
            let g = wide(coefficient);
            let probe = ScaledValue::new(if column == branch { -1.0 } else { 0.0 });
            [[g[0], v[1], one], [g[1], v[0], one], [probe, v[1], one]]
        }))?,
    ];
    if cancelled.get() || abort.is_aborted() {
        return Err(SimulationError::Aborted);
    }
    Ok([a, x, b, c, d, e])
}

/// How small Tian's numerator may be, against the sum of its terms'
/// magnitudes, before it is only what rounding left of their cancellation.
///
/// The numerator `p + q - 2pq + 2bc` is summed exactly from the six solved
/// quantities, so all its error is their rounding: a unit or so of each,
/// times however much the circuit's conditioning amplified it in the solve,
/// which the six quantities cannot show. A probe that closes no loop has a
/// numerator of exactly zero, which the solves return as that rounding: up
/// to 210 units of it in the open probes measured, while every measured
/// loop gain, however small, kept its numerator within two decimal digits
/// of its terms. The floor sits 300 times above that rounding; a numerator
/// below it has lost eleven of its sixteen digits to cancellation before
/// any amplification, so the loop gain there is zero to working precision,
/// and no margin or crossover is read from its phase.
const CANCELLATION_FLOOR: Value = 65536.0 * f64::EPSILON;

/// Whether `numerator`, Tian's `p + q - 2pq + 2bc`, is within
/// [`CANCELLATION_FLOOR`] of the sum of its terms' magnitudes.
fn is_rounding_residue(numerator: WideComplex, [p, q, b, c]: [WideComplex; 4]) -> bool {
    let size = |value: WideComplex| {
        value[0]
            .multiply(value[0])
            .plus(value[1].multiply(value[1]))
            .sqrt()
    };
    let two = ScaledValue::new(2.0);
    let (p, q, b, c) = (size(p), size(q), size(b), size(c));
    let terms = p
        .plus(q)
        .plus(two.multiply(p.multiply(q)))
        .plus(two.multiply(b.multiply(c)));
    !terms.is_zero() && size(numerator).divide(terms).binary64() <= CANCELLATION_FLOOR
}

/// The return ratio from Tian's six quantities, or zero where its numerator
/// is rounding left of a cancellation ([`CANCELLATION_FLOOR`]).
fn return_ratio(terms: [WideComplex; 6]) -> Result<Complex64, SimulationError> {
    let [a, x, b, c, d, e] = terms;
    let one = ScaledValue::new(1.0);
    // The two forms are algebraically identical using a+x=d+e=1.
    // Select the smaller pair to avoid cancellation against rounded unity.
    let (p, q) = if magnitude(a) + magnitude(d) <= magnitude(x) + magnitude(e) {
        (a, d)
    } else {
        (x, e)
    };
    let numerator = combination(p, q, b, c, 1.0)?;
    if is_rounding_residue(numerator, [p, q, b, c]) {
        return Ok(Complex64::new(0.0, 0.0));
    }
    let denominator = if magnitude(a) + magnitude(e) <= magnitude(x) + magnitude(d) {
        combination(a, e, b, c, -1.0)?
    } else {
        combination(x, d, b, c, -1.0)?
    };
    let norm = [
        [denominator[0], denominator[0], one],
        [denominator[1], denominator[1], one],
    ];
    let real = ScaledValue::sum_triple_products_ratio(
        [
            [numerator[0], denominator[0], one],
            [numerator[1], denominator[1], one],
        ]
        .into_iter(),
        norm.into_iter(),
    )
    .map_err(arithmetic)?;
    let imag = ScaledValue::sum_triple_products_ratio(
        [
            [numerator[1], denominator[0], one],
            [numerator[0].negated(), denominator[1], one],
        ]
        .into_iter(),
        norm.into_iter(),
    )
    .map_err(arithmetic)?;
    let narrow = |value: ScaledValue| {
        let result = value.binary64();
        if !result.is_finite() || (result == 0.0 && !value.is_zero()) {
            Err(SimulationError::Circuit(
                "STB loop gain exceeds finite representable precision".into(),
            ))
        } else {
            Ok(result)
        }
    };
    Ok(Complex64::new(narrow(real)?, narrow(imag)?))
}
