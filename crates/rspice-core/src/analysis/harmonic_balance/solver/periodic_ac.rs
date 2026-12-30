//! Periodic small-signal (conversion-matrix) solve around a converged
//! large-signal harmonic-balance operating point.
//!
//! The large-signal solution defines a periodically time-varying small-signal
//! conductance g(t) at every nonlinear device. A stimulus at absolute
//! frequency `offset + m*f0` mixes through g(t) into responses at every
//! `offset + k*f0`. With the sideband phasors kept TWO-SIDED (negative k are
//! independent unknowns, not conjugates), multiplication by real g(t) is
//! exactly the Toeplitz operator `G[k-m]` built from the Fourier coefficients
//! of g(t), with `G[-d] = conj(G[d])`. No conjugate (Hankel) coupling exists
//! in this representation, so the conversion solve below is exact for the
//! memoryless device set the HB runtime supports.

use super::*;
use crate::numerics::scaled_noise::{
    ScaledComplex, ScaledComplexAccumulator, scaled_complex_product3, scaled_flicker_cross_term,
    scaled_flicker_term, validate_scaled_complex,
};
use std::collections::BTreeMap;
use std::f64::consts::PI;

mod adjoint;
mod neutral_phase;
mod noise_correlation;
mod period_steps;
mod product;
#[cfg(test)]
mod wide_tests;
mod wide_window;
pub(crate) use adjoint::{PeriodicAdjoints, PeriodicCurrentTransfer, PeriodicObservation};
use neutral_phase::{
    NeutralPhaseOperator, NoiseAdjointOperator, NoisePreconditioner, refine_krylov_candidate,
};
pub(crate) use noise_correlation::{PeriodicNoiseOutput, PeriodicNoiseProjection};
use product::{AffineEntry, SampledEntry};
use wide_window::{PeriodMemory, WideWindow};

type PeriodicSpectrum = (usize, usize, Vec<Complex64>);

/// A steady state's small-signal conductance and capacitance spectra, as
/// [`HbSolver::conductance_spectra`] and [`HbSolver::capacitance_spectra`]
/// build them.
#[derive(Debug, Default)]
pub(super) struct SmallSignalSpectra {
    pub(super) conductance: Vec<PeriodicSpectrum>,
    pub(super) capacitance: Vec<PeriodicSpectrum>,
    memory: PeriodMemory,
}

/// The spectra a solver last built, with the harmonic count and the steady
/// state's coordinates they were built from. Adding a device or setting the
/// behavioural sources drops them.
#[derive(Debug)]
pub(super) struct SmallSignalSpectraCache {
    harmonics: usize,
    x: Vec<Vec<Complex64>>,
    branches: Vec<Vec<Complex64>>,
    junction_bias: Option<super::native_bjt::PeriodicJunctionBias>,
    spectra: std::sync::Arc<SmallSignalSpectra>,
}

impl SmallSignalSpectraCache {
    /// Whether these spectra were built from `state` to `harmonics`
    /// harmonics: every coordinate the device evaluation reads is the same
    /// to the bit.
    fn holds(&self, state: &HbSolverState, harmonics: usize) -> bool {
        let same = |left: &[Vec<Complex64>], right: &[Vec<Complex64>]| {
            left.len() == right.len()
                && left.iter().zip(right).all(|(left, right)| {
                    left.len() == right.len()
                        && left.iter().zip(right).all(|(left, right)| {
                            left.re.to_bits() == right.re.to_bits()
                                && left.im.to_bits() == right.im.to_bits()
                        })
                })
        };
        self.harmonics == harmonics
            && same(&self.x, &state.x)
            && same(&self.branches, &state.mna_branch_currents)
            && match (&self.junction_bias, &state.junction_bias) {
                (None, None) => true,
                (Some(kept), Some(asked)) => kept.same_bits(asked),
                _ => false,
            }
    }
}

#[cfg(test)]
thread_local! {
    static SMALL_SIGNAL_SPECTRA_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many times this thread has built a steady state's small-signal
/// spectra by evaluating its devices.
#[cfg(test)]
pub(crate) fn small_signal_spectra_builds() -> usize {
    SMALL_SIGNAL_SPECTRA_BUILDS.with(std::cell::Cell::get)
}

#[cfg(test)]
/// The highest harmonic at which any of `spectra` holds a coefficient above
/// `reltol` times the largest magnitude in its own row, pumped or `fixed`.
///
/// Each row is one equation, so each is judged in its own units: a branch
/// constraint's unit stamps never hide a node's microsiemens of pumped
/// conductance, and a roundoff-level coupling beside a real one never counts
/// as a spectrum that does not decay.
fn spectral_reach(
    spectra: &[PeriodicSpectrum],
    fixed: &[(usize, usize, Value)],
    reltol: Value,
) -> usize {
    visit_conversion_steps(spectra, fixed, reltol, |_, _, _| {})
}

/// The forward system can move a signal in a *column* into another
/// sideband of a row. The transpose moves a row signal into a column.
fn visit_conversion_steps(
    spectra: &[PeriodicSpectrum],
    fixed: &[(usize, usize, Value)],
    reltol: Value,
    mut visit: impl FnMut(usize, usize, usize),
) -> usize {
    let mut scale = BTreeMap::<usize, Value>::new();
    for &(row, _, value) in fixed {
        let largest = scale.entry(row).or_insert(0.0);
        *largest = largest.max(value.abs());
    }
    for (row, _, spectrum) in spectra {
        let largest = scale.entry(*row).or_insert(0.0);
        for coefficient in spectrum {
            *largest = largest.max(coefficient.norm());
        }
    }
    spectra
        .iter()
        .filter_map(|(row, column, spectrum)| {
            let floor = reltol * scale.get(row).copied().unwrap_or(0.0);
            let reach = spectrum
                .iter()
                .rposition(|coefficient| coefficient.norm() > floor)?;
            if reach > 0 {
                visit(*row, *column, reach);
            }
            Some(reach)
        })
        .max()
        .unwrap_or(0)
}

fn complex_is_finite(value: Complex64) -> bool {
    value.re.is_finite() && value.im.is_finite()
}

fn try_zeroed_complex_values(count: usize, context: &str) -> Result<Vec<Complex64>, HbError> {
    let mut values = Vec::new();
    values.try_reserve_exact(count).map_err(|error| {
        HbError::InvalidCircuit(format!(
            "{context} allocation failed for {count} complex values: {error}"
        ))
    })?;
    values.resize(count, Complex64::new(0.0, 0.0));
    Ok(values)
}

#[inline]
fn finite_product_is_representable(left: Value, right: Value) -> bool {
    let product = left * right;
    product.is_finite() && (left == 0.0 || right == 0.0 || product != 0.0)
}

fn periodic_sideband_geometry(
    context: &str,
    num_unknowns: usize,
    sideband_min: i32,
    sideband_max: i32,
) -> Result<(usize, usize, usize), HbError> {
    let span = i64::from(sideband_max) - i64::from(sideband_min);
    if span < 0 {
        return Err(HbError::InvalidCircuit(format!(
            "{context} sideband range is empty"
        )));
    }
    let count = span.checked_add(1).ok_or_else(|| {
        HbError::InvalidCircuit(format!("{context} sideband count overflows i64"))
    })?;
    let sidebands = usize::try_from(count).map_err(|_| {
        HbError::InvalidCircuit(format!(
            "{context} sideband count {count} exceeds this platform"
        ))
    })?;
    let span = usize::try_from(span).map_err(|_| {
        HbError::InvalidCircuit(format!("{context} sideband span exceeds this platform"))
    })?;
    let unknowns = num_unknowns.checked_mul(sidebands).ok_or_else(|| {
        HbError::InvalidCircuit(format!(
            "{context} lifted dimension {num_unknowns} MNA unknowns x {sidebands} sidebands overflows usize"
        ))
    })?;
    Ok((sidebands, unknowns, span))
}

/// Which unknowns of a sideband system reference which, over whole unknowns
/// (every sideband of one), for finding the coordinates no stimulus reaches.
///
/// Unknowns whose equations reference only one another, with no right-hand
/// side among them, solve to exactly zero: the system is block triangular
/// with them as a diagonal block, which is nonsingular wherever the system
/// is. PSP's noise nodes are such a block in periodic AC, which drives the
/// circuit at its input alone. A Krylov candidate carries rounding remnants
/// there (1e-33 beside unit-scale unknowns), each a componentwise error of
/// one however small, which no correction removes; the structure proves the
/// zero, so the remnants are set to it before the independent certificate
/// reads the candidate. Reading whole unknowns can only prove fewer zeros.
struct SidebandReach {
    sidebands: usize,
    /// For each unknown, the unknowns whose equations reference it.
    referenced_by: Vec<Vec<usize>>,
}

impl SidebandReach {
    /// The reach of the `dimension`-coordinate system whose entries `visit`
    /// gives as `(row, column)`; `transposed` reads each as equation
    /// `column`'s coefficient of unknown `row`.
    fn new(
        dimension: usize,
        sidebands: usize,
        transposed: bool,
        visit: impl FnOnce(&mut dyn FnMut(usize, usize, Complex64)),
    ) -> Self {
        let sidebands = sidebands.max(1);
        let mut referenced_by: Vec<Vec<usize>> = vec![Vec::new(); dimension.div_ceil(sidebands)];
        visit(&mut |row, column, value| {
            if value == Complex64::ZERO {
                return;
            }
            let (equation, unknown) = if transposed {
                (column, row)
            } else {
                (row, column)
            };
            let (equation, unknown) = (equation / sidebands, unknown / sidebands);
            if equation == unknown {
                return;
            }
            if let Some(list) = referenced_by.get_mut(unknown)
                && let Err(position) = list.binary_search(&equation)
            {
                list.insert(position, equation);
            }
        });
        Self {
            sidebands,
            referenced_by,
        }
    }

    /// Set each coordinate of `solution` that no nonzero of `rhs` reaches to
    /// the exact zero the structure proves.
    fn zero_unreached(&self, rhs: &[Complex64], solution: &mut [Complex64]) {
        let mut reached = vec![false; self.referenced_by.len()];
        let mut pending = Vec::new();
        for (coordinate, value) in rhs.iter().enumerate() {
            let unknown = coordinate / self.sidebands;
            if *value != Complex64::ZERO && !reached[unknown] {
                reached[unknown] = true;
                pending.push(unknown);
            }
        }
        while let Some(unknown) = pending.pop() {
            for &equation in &self.referenced_by[unknown] {
                if !reached[equation] {
                    reached[equation] = true;
                    pending.push(equation);
                }
            }
        }
        for (coordinate, value) in solution.iter_mut().enumerate() {
            if !reached[coordinate / self.sidebands] {
                *value = Complex64::ZERO;
            }
        }
    }
}

fn validate_periodic_state(
    state: &HbSolverState,
    num_nodes: usize,
    context: &str,
) -> Result<(), HbError> {
    if state.x.len() != num_nodes {
        return Err(HbError::InvalidCircuit(format!(
            "{context} state has {} node spectra for a {num_nodes}-node solver",
            state.x.len()
        )));
    }
    for (node, spectrum) in state.x.iter().enumerate() {
        if spectrum.is_empty() {
            return Err(HbError::InvalidCircuit(format!(
                "{context} state node {node} has no spectral coefficients"
            )));
        }
        if let Some((harmonic, value)) = spectrum
            .iter()
            .copied()
            .enumerate()
            .find(|(_, value)| !complex_is_finite(*value))
        {
            return Err(HbError::NonFiniteSample(format!(
                "{context} state node {node} harmonic {harmonic} is non-finite ({:+.6e}{:+.6e}j)",
                value.re, value.im
            )));
        }
    }
    Ok(())
}

pub(crate) fn normalize_scaled_noise_waveform(
    waveform: &[super::devices::ScaledNonnegative],
) -> Result<(Vec<Value>, i32), &'static str> {
    if waveform
        .iter()
        .any(|sample| !sample.mantissa.is_finite() || sample.mantissa < 0.0)
    {
        return Err("a scaled waveform sample has an invalid mantissa");
    }
    let Some(common_exponent) = waveform
        .iter()
        .filter(|sample| sample.mantissa > 0.0)
        .map(|sample| sample.exponent)
        .max()
    else {
        return Ok((vec![0.0; waveform.len()], 0));
    };

    let mut normalized = Vec::with_capacity(waveform.len());
    for sample in waveform {
        if sample.mantissa == 0.0 {
            normalized.push(0.0);
            continue;
        }
        if !(1.0..2.0).contains(&sample.mantissa) {
            return Err("a nonzero scaled waveform mantissa is not normalized");
        }
        let shift = sample
            .exponent
            .checked_sub(common_exponent)
            .ok_or("a scaled waveform exponent range exceeds this platform")?;
        let value = libm::scalbn(sample.mantissa, shift);
        if !value.is_finite() || value <= 0.0 {
            return Err("a nonzero waveform sample is not representable at the common scale");
        }
        if value < Value::MIN_POSITIVE {
            let reverse_shift = shift
                .checked_neg()
                .ok_or("a scaled waveform reverse exponent exceeds this platform")?;
            let recovered = libm::scalbn(value, reverse_shift);
            if recovered.to_bits() != sample.mantissa.to_bits() {
                return Err("a nonzero waveform sample would round at the common scale");
            }
        }
        normalized.push(value);
    }
    Ok((normalized, common_exponent))
}

/// Sum scaled noise terms before crossing binary64's physical exponent
/// range. This avoids separately rounding or underflowing terms whose complete
/// Hermitian sum is representable. Terms that cannot be aligned exactly are
/// rejected rather than silently discarded.
#[cfg(test)]
fn materialize_scaled_complex_sum(
    terms: &[ScaledComplex],
) -> Result<(Complex64, Value), &'static str> {
    for &term in terms {
        validate_scaled_complex(term)?;
    }
    let Some(common_exponent) = terms
        .iter()
        .copied()
        .filter(|term| !term.is_zero())
        .map(|term| term.exponent)
        .max()
    else {
        return Ok((Complex64::new(0.0, 0.0), 0.0));
    };
    let mut accumulator = ScaledComplexAccumulator::new(common_exponent);
    for &term in terms {
        accumulator.add(term)?;
    }
    accumulator.finish()
}

fn visit_white_noise_terms(
    gains: &[Complex64],
    other_gains: &[Complex64],
    psd: &[Complex64],
    binary_scale_exponent: i32,
    mut visit: impl FnMut(ScaledComplex) -> Result<(), &'static str>,
) -> Result<usize, &'static str> {
    // Covariance is Hermitian Toeplitz with support |k-m| <= radius.
    // A stationary source therefore visits one term per common sideband,
    // including when the intensity transform is explicitly zero-padded.
    let Some(radius) = psd.iter().rposition(|&value| value != Complex64::ZERO) else {
        return Ok(0);
    };
    let mut term_count = 0usize;
    for (k_idx, &gain_k) in gains.iter().enumerate() {
        let start = k_idx.saturating_sub(radius);
        if start >= other_gains.len() {
            break;
        }
        let end = k_idx.saturating_add(radius + 1).min(other_gains.len());
        for (index, &gain_m) in other_gains[start..end].iter().enumerate() {
            let m_idx = start + index;
            let s_d = if k_idx >= m_idx {
                psd[k_idx - m_idx]
            } else {
                psd[m_idx - k_idx].conj()
            };
            visit(scaled_complex_product3(
                gain_k,
                gain_m.conj(),
                s_d,
                binary_scale_exponent,
            )?)?;
            term_count = term_count.saturating_add(1);
        }
    }
    Ok(term_count)
}

/// Transfer from one independent stationary-noise sideband through its real
/// periodic amplitude and the circuit's plain-transpose adjoint. In the
/// c-convention this is B_m = sum_k A_k u_(k-m), without conjugating A_k.
/// Keep the gain scaled until it is squared and combined with the source law.
fn modulated_noise_gain(
    gains: &[Complex64],
    modulation: &[Complex64],
    stationary_index: i64,
) -> Result<ScaledComplex, &'static str> {
    let harmonics = (modulation.len() - 1) as i64;
    let first = (stationary_index - harmonics).max(0) as usize;
    let end = (stationary_index + harmonics + 1)
        .min(gains.len() as i64)
        .max(0) as usize;
    let visit_terms = |visit: &mut dyn FnMut(ScaledComplex) -> Result<(), &'static str>| {
        for (k, &gain) in gains.iter().enumerate().take(end).skip(first) {
            let difference = k as i64 - stationary_index;
            let amplitude = modulation[difference.unsigned_abs() as usize];
            let amplitude = if difference < 0 {
                amplitude.conj()
            } else {
                amplitude
            };
            visit(scaled_complex_product3(
                gain,
                amplitude,
                Complex64::new(1.0, 0.0),
                0,
            )?)?;
        }
        Ok::<_, &'static str>(())
    };
    let mut common_exponent = None;
    visit_terms(&mut |term| {
        if !term.is_zero() {
            common_exponent =
                Some(common_exponent.map_or(term.exponent, |e: i32| e.max(term.exponent)));
        }
        Ok(())
    })?;
    let Some(common_exponent) = common_exponent else {
        return Ok(ScaledComplex::ZERO);
    };
    let mut accumulator = ScaledComplexAccumulator::new(common_exponent);
    visit_terms(&mut |term| accumulator.add(term))?;
    let (sum, _) = accumulator.normalized_sum()?;
    scaled_complex_product3(
        sum,
        Complex64::new(1.0, 0.0),
        Complex64::new(1.0, 0.0),
        common_exponent,
    )
}

/// Visit the complete source power at retained binary scales. Both mechanisms
/// must enter the compensated sum before any term is rounded to physical units.
fn visit_periodic_noise_terms(
    gains: &[Complex64],
    other_gains: &[Complex64],
    source: &PeriodicNoiseSource,
    sideband_min: i32,
    offset_hz: Value,
    fundamental_hz: Value,
    mut visit: impl FnMut(ScaledComplex) -> Result<(), &'static str>,
) -> Result<usize, HbError> {
    let mut term_count = visit_white_noise_terms(
        gains,
        other_gains,
        &source.psd,
        source.binary_scale_exponent,
        &mut visit,
    )
    .map_err(|reason| {
        HbError::InvalidCircuit(format!(
            "pnoise source '{}' white-noise term is invalid: {reason}",
            source.name
        ))
    })?;
    if let Some(flicker) = &source.flicker
        && flicker.coefficient != 0.0
    {
        // Combine correlated modulation paths before squaring their gains.
        // The stationary-source support extends beyond the circuit window by
        // the modulation bandwidth, including frequency translation at K=0.
        let harmonics = (flicker.modulation.len() - 1) as i64;
        for m in -harmonics..gains.len() as i64 + harmonics {
            let k = i64::from(sideband_min) + m;
            let gain = modulated_noise_gain(gains, &flicker.modulation, m).map_err(|reason| {
                HbError::InvalidCircuit(format!(
                    "pnoise source '{}' flicker modulation is invalid at sideband {k}: {reason}",
                    source.name
                ))
            })?;
            if gain.is_zero() {
                continue;
            }
            let sideband_frequency = (k as Value).mul_add(fundamental_hz, offset_hz);
            if !sideband_frequency.is_finite() {
                return Err(HbError::InvalidCircuit(format!(
                    "pnoise source '{}' has a non-finite sideband frequency at k={k}",
                    source.name
                )));
            }
            let frequency = sideband_frequency.abs();
            if frequency == 0.0 && flicker.exponent > 0.0 {
                return Err(HbError::InvalidCircuit(format!(
                    "pnoise source '{}' has singular 1/f noise at the zero-frequency sideband k={k}",
                    source.name
                )));
            }
            let term = if std::ptr::eq(gains, other_gains) {
                // Preserve the single-output power path, including its range
                // certification, for diagonal covariance entries.
                scaled_flicker_term(
                    gain.mantissa,
                    gain.exponent,
                    flicker.coefficient,
                    source.binary_scale_exponent,
                    frequency,
                    flicker.exponent,
                )
            } else {
                modulated_noise_gain(other_gains, &flicker.modulation, m).and_then(|other| {
                    scaled_flicker_cross_term(
                        gain,
                        other,
                        flicker.coefficient,
                        source.binary_scale_exponent,
                        frequency,
                        flicker.exponent,
                    )
                })
            };
            term.and_then(&mut visit).map_err(|reason| {
                HbError::InvalidCircuit(format!(
                    "pnoise source '{}' flicker-noise term is invalid at sideband {k}: {reason}",
                    source.name
                ))
            })?;
            term_count = term_count.saturating_add(1);
        }
    }
    Ok(term_count)
}

/// One small-signal excitation column: current injections applied at a single
/// input sideband.
#[derive(Debug, Clone)]
pub struct PeriodicAcExcitation {
    /// Input sideband index m: the stimulus sits at `offset + m*f0`.
    pub sideband: i32,
    /// Current injected INTO each node: `(node index, phasor amplitude)`.
    pub injections: Vec<(usize, Complex64)>,
}

/// Sideband conversion admittance represented by sparse linear stamps and
/// periodic coupling spectra.  It supports both the forward PAC product and
/// the plain-transpose product required by the PNoise adjoint.
struct PeriodicConversionOperator<'a> {
    num_nodes: usize,
    num_sidebands: usize,
    sideband_min: i32,
    offset_hz: Value,
    fundamental_hz: Value,
    g_matrix: &'a [(usize, usize, Value)],
    c_matrix: &'a [(usize, usize, Value)],
    l_matrix: &'a [(usize, usize, Value)],
    mna_branches: &'a [ExactMnaBranch],
    mna_static_entries: &'a [(usize, usize, Value)],
    mna_inductance_entries: &'a [(usize, usize, Value)],
    periodic_networks: &'a [ExactPeriodicNetwork],
    g_spectra: &'a [PeriodicSpectrum],
    c_spectra: &'a [PeriodicSpectrum],
}

impl PeriodicConversionOperator<'_> {
    #[inline]
    fn num_unknowns(&self) -> Option<usize> {
        self.num_nodes.checked_add(self.mna_branches.len())
    }

    #[inline]
    fn omega(&self, sideband_index: usize) -> Value {
        let k = i64::from(self.sideband_min) + sideband_index as i64;
        2.0 * PI * (k as Value).mul_add(self.fundamental_hz, self.offset_hz)
    }

    /// Whether `coefficient` times every sideband's angular frequency is
    /// representable. The frequencies rise from the lowest sideband to the
    /// highest, so the largest and the least nonzero magnitude sit at the
    /// window's ends or beside zero.
    fn every_omega_times_is_representable(&self, coefficient: Complex64) -> bool {
        let last = self.num_sidebands - 1;
        let nearest = -(self.offset_hz / self.fundamental_hz) - Value::from(self.sideband_min);
        let nearest = nearest.floor().clamp(0.0, last as Value) as usize;
        let around = nearest.saturating_sub(1)..=(nearest + 2).min(last);
        [0, last].into_iter().chain(around).all(|sideband| {
            let omega = self.omega(sideband);
            finite_product_is_representable(omega, coefficient.re)
                && finite_product_is_representable(omega, coefficient.im)
        })
    }

    fn validate(&self, context: &str) -> Result<(), HbError> {
        let declared_span = self.num_sidebands.checked_sub(1).ok_or_else(|| {
            HbError::InvalidCircuit(format!("{context} operator has no sidebands"))
        })?;
        let declared_span = i64::try_from(declared_span).map_err(|_| {
            HbError::InvalidCircuit(format!(
                "{context} sideband count exceeds the i64 representation"
            ))
        })?;
        let sideband_max = i64::from(self.sideband_min)
            .checked_add(declared_span)
            .and_then(|value| i32::try_from(value).ok())
            .ok_or_else(|| {
                HbError::InvalidCircuit(format!(
                    "{context} sideband range exceeds the i32 representation"
                ))
            })?;
        let num_unknowns = self.num_unknowns().ok_or_else(|| {
            HbError::InvalidCircuit(format!(
                "{context} node and branch unknown count overflows usize"
            ))
        })?;
        let (sidebands, unknowns, _) =
            periodic_sideband_geometry(context, num_unknowns, self.sideband_min, sideband_max)?;
        if sidebands != self.num_sidebands {
            return Err(HbError::InvalidCircuit(format!(
                "{context} operator declares {} sidebands but its range contains {sidebands}",
                self.num_sidebands
            )));
        }
        if unknowns == 0 {
            return Err(HbError::InvalidCircuit(format!(
                "{context} operator has no unknowns"
            )));
        }
        if !self.l_matrix.is_empty()
            && self
                .mna_branches
                .iter()
                .any(|branch| matches!(branch, ExactMnaBranch::Inductor { .. }))
        {
            return Err(HbError::InvalidCircuit(format!(
                "{context} mixes nodal inductor admittances with exact inductor MNA branches"
            )));
        }
        if !self.offset_hz.is_finite() || self.offset_hz < 0.0 {
            return Err(HbError::InvalidCircuit(format!(
                "{context} offset frequency must be finite and non-negative, got {}",
                self.offset_hz
            )));
        }
        if !self.fundamental_hz.is_finite() || self.fundamental_hz <= 0.0 {
            return Err(HbError::InvalidCircuit(format!(
                "{context} fundamental frequency must be finite and positive, got {}",
                self.fundamental_hz
            )));
        }

        for sideband_index in 0..self.num_sidebands {
            let omega = self.omega(sideband_index);
            if !omega.is_finite() {
                return Err(HbError::InvalidCircuit(format!(
                    "{context} sideband {} has a non-representable angular frequency",
                    i64::from(self.sideband_min) + sideband_index as i64
                )));
            }
        }

        for (entry, &(row, column, value)) in self.g_matrix.iter().enumerate() {
            if !value.is_finite() {
                return Err(HbError::InvalidCircuit(format!(
                    "{context} static conductance entry #{entry} ({row}, {column}) is non-finite"
                )));
            }
        }
        for (entry, &(row, column, value)) in self.c_matrix.iter().enumerate() {
            if !value.is_finite() {
                return Err(HbError::InvalidCircuit(format!(
                    "{context} static capacitance entry #{entry} ({row}, {column}) is non-finite"
                )));
            }
            for sideband_index in 0..self.num_sidebands {
                let omega = self.omega(sideband_index);
                if !finite_product_is_representable(omega, value) {
                    return Err(HbError::InvalidCircuit(format!(
                        "{context} static capacitance entry #{entry} ({row}, {column}) produces a non-representable admittance at sideband {}",
                        i64::from(self.sideband_min) + sideband_index as i64
                    )));
                }
            }
        }
        for (entry, &(row, column, inductance)) in self.l_matrix.iter().enumerate() {
            if !inductance.is_finite() || inductance == 0.0 {
                return Err(HbError::InvalidCircuit(format!(
                    "{context} static inductance entry #{entry} ({row}, {column}) must be finite and nonzero"
                )));
            }
            for sideband_index in 0..self.num_sidebands {
                let omega = self.omega(sideband_index);
                if omega != 0.0 {
                    let admittance = 1.0 / (omega * inductance);
                    if !admittance.is_finite() || admittance == 0.0 {
                        return Err(HbError::InvalidCircuit(format!(
                            "{context} inductance entry #{entry} ({row}, {column}) has a non-representable admittance at sideband {}",
                            i64::from(self.sideband_min) + sideband_index as i64
                        )));
                    }
                }
            }
        }
        for (branch_index, branch) in self.mna_branches.iter().enumerate() {
            let expected_ordinal = branch_index.checked_add(1).ok_or_else(|| {
                HbError::InvalidCircuit(format!(
                    "{context} MNA branch ordinal exceeds this platform"
                ))
            })?;
            let (branch_ordinal, node_pos, node_neg) = branch.ordinal_and_terminals();
            if branch_ordinal != expected_ordinal {
                return Err(HbError::InvalidCircuit(format!(
                    "{context} MNA branch slot {branch_index} carries canonical ordinal {branch_ordinal}; expected {expected_ordinal}"
                )));
            }
            if node_pos > self.num_nodes || node_neg > self.num_nodes {
                return Err(HbError::InvalidCircuit(format!(
                    "{context} MNA branch #{branch_index} references node pair ({node_pos}, {node_neg}) outside 0..={}",
                    self.num_nodes
                )));
            }
            if node_pos == node_neg && !branch.has_no_terminals() {
                return Err(HbError::InvalidCircuit(format!(
                    "{context} MNA branch #{branch_index} has identical terminals"
                )));
            }
            if let ExactMnaBranch::Inductor { inductance, .. } = branch {
                if !inductance.is_finite() || *inductance == 0.0 {
                    return Err(HbError::InvalidCircuit(format!(
                        "{context} inductor branch #{branch_index} must have finite nonzero inductance"
                    )));
                }
                for sideband_index in 0..self.num_sidebands {
                    let omega = self.omega(sideband_index);
                    if !finite_product_is_representable(omega, *inductance) {
                        return Err(HbError::InvalidCircuit(format!(
                            "{context} inductor branch #{branch_index} has a non-representable impedance at sideband {}",
                            i64::from(self.sideband_min) + sideband_index as i64
                        )));
                    }
                }
            }
            if let ExactMnaBranch::Resistor {
                small_signal_resistance,
                ..
            } = branch
                && !small_signal_resistance.is_finite()
            {
                return Err(HbError::InvalidCircuit(format!(
                    "{context} resistor branch #{branch_index} has non-finite small-signal resistance"
                )));
            }
        }
        for (entry, &(row, column, value)) in self.mna_static_entries.iter().enumerate() {
            if row >= unknowns || column >= unknowns || !value.is_finite() {
                return Err(HbError::InvalidCircuit(format!(
                    "{context} controlled-source entry #{entry} ({row}, {column}, {value}) is malformed for {unknowns} unknowns"
                )));
            }
        }
        for (entry, &(row, column, inductance)) in self.mna_inductance_entries.iter().enumerate() {
            if row < self.num_nodes
                || column < self.num_nodes
                || row >= unknowns
                || column >= unknowns
                || row == column
                || !inductance.is_finite()
            {
                return Err(HbError::InvalidCircuit(format!(
                    "{context} mutual-inductance entry #{entry} ({row}, {column}, {inductance}) is malformed for {unknowns} unknowns"
                )));
            }
            for sideband_index in 0..self.num_sidebands {
                if !finite_product_is_representable(self.omega(sideband_index), inductance) {
                    return Err(HbError::InvalidCircuit(format!(
                        "{context} mutual-inductance entry #{entry} has a non-representable impedance at sideband {}",
                        i64::from(self.sideband_min) + sideband_index as i64
                    )));
                }
            }
        }
        for network in self.periodic_networks {
            for sideband_index in 0..self.num_sidebands {
                network.try_visit_direct_entries(
                    self.omega(sideband_index),
                    unknowns,
                    |_, _, _| {},
                )?;
            }
        }
        for (kind, spectra) in [
            ("conductance", self.g_spectra),
            ("capacitance", self.c_spectra),
        ] {
            for (entry, &(row, column, ref spectrum)) in spectra.iter().enumerate() {
                if row >= num_unknowns || column >= num_unknowns {
                    return Err(HbError::InvalidCircuit(format!(
                        "{context} periodic {kind} entry #{entry} ({row}, {column}) is outside its {}-unknown MNA operator",
                        num_unknowns
                    )));
                }
                if spectrum.is_empty() {
                    return Err(HbError::InvalidCircuit(format!(
                        "{context} periodic {kind} entry #{entry} ({row}, {column}) has no coefficients"
                    )));
                }
                for (harmonic, &coefficient) in spectrum.iter().enumerate() {
                    if !complex_is_finite(coefficient) {
                        return Err(HbError::InvalidCircuit(format!(
                            "{context} periodic {kind} entry #{entry} ({row}, {column}) harmonic {harmonic} is non-finite"
                        )));
                    }
                    if kind == "capacitance"
                        && !self.every_omega_times_is_representable(coefficient)
                    {
                        for sideband_index in 0..self.num_sidebands {
                            let omega = self.omega(sideband_index);
                            if !finite_product_is_representable(omega, coefficient.re)
                                || !finite_product_is_representable(omega, coefficient.im)
                            {
                                return Err(HbError::InvalidCircuit(format!(
                                    "{context} periodic capacitance entry #{entry} ({row}, {column}) harmonic {harmonic} produces a non-representable admittance at sideband {}",
                                    i64::from(self.sideband_min) + sideband_index as i64
                                )));
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    #[inline]
    fn accumulate(
        &self,
        output: &mut [Complex64],
        input: &[Complex64],
        row: usize,
        column: usize,
        value: Complex64,
        transpose: bool,
    ) {
        if transpose {
            output[column] += value * input[row];
        } else {
            output[row] += value * input[column];
        }
    }

    fn visit_entries(&self, mut visitor: impl FnMut(usize, usize, Complex64)) {
        self.visit_fixed_entries(&mut visitor);
        self.visit_pumped_entries(visitor);
    }

    /// The entries of the elements that do not vary over the period, each on
    /// one sideband's diagonal.
    fn visit_fixed_entries(&self, mut visitor: impl FnMut(usize, usize, Complex64)) {
        let n = self.num_nodes;
        let s = self.num_sidebands;
        for k_idx in 0..s {
            let omega_k = self.omega(k_idx);
            for &(i, j, g) in self.g_matrix {
                if i < n && j < n {
                    visitor(i * s + k_idx, j * s + k_idx, Complex64::new(g, 0.0));
                }
            }
            for &(i, j, c) in self.c_matrix {
                if i < n && j < n {
                    visitor(
                        i * s + k_idx,
                        j * s + k_idx,
                        Complex64::new(0.0, omega_k) * c,
                    );
                }
            }
            for &(i, j, l) in self.l_matrix {
                if i < n && j < n {
                    let admittance = if omega_k == 0.0 {
                        Complex64::new(inductor_dc_short_admittance(l), 0.0)
                    } else {
                        Complex64::new(0.0, -1.0 / (omega_k * l))
                    };
                    visitor(i * s + k_idx, j * s + k_idx, admittance);
                }
            }
        }

        for (branch_index, branch) in self.mna_branches.iter().enumerate() {
            let branch_unknown = n + branch_index;
            let (_, node_pos, node_neg) = branch.ordinal_and_terminals();
            for k_idx in 0..s {
                let branch_coordinate = branch_unknown * s + k_idx;
                if node_pos > 0 {
                    let node_coordinate = (node_pos - 1) * s + k_idx;
                    visitor(node_coordinate, branch_coordinate, Complex64::new(1.0, 0.0));
                    if !matches!(
                        branch,
                        ExactMnaBranch::ConstitutivePort { .. }
                            | ExactMnaBranch::AuxiliaryState { .. }
                    ) {
                        visitor(branch_coordinate, node_coordinate, Complex64::new(1.0, 0.0));
                    }
                }
                if node_neg > 0 {
                    let node_coordinate = (node_neg - 1) * s + k_idx;
                    visitor(
                        node_coordinate,
                        branch_coordinate,
                        Complex64::new(-1.0, 0.0),
                    );
                    if !matches!(
                        branch,
                        ExactMnaBranch::ConstitutivePort { .. }
                            | ExactMnaBranch::AuxiliaryState { .. }
                    ) {
                        visitor(
                            branch_coordinate,
                            node_coordinate,
                            Complex64::new(-1.0, 0.0),
                        );
                    }
                }
                if let ExactMnaBranch::Inductor { inductance, .. } = branch {
                    visitor(
                        branch_coordinate,
                        branch_coordinate,
                        Complex64::new(0.0, -self.omega(k_idx) * *inductance),
                    );
                }
                if let ExactMnaBranch::Resistor {
                    small_signal_resistance,
                    ..
                } = branch
                {
                    visitor(
                        branch_coordinate,
                        branch_coordinate,
                        Complex64::new(-*small_signal_resistance, 0.0),
                    );
                }
            }
        }

        for &(row, column, value) in self.mna_static_entries {
            for k_idx in 0..s {
                visitor(
                    row * s + k_idx,
                    column * s + k_idx,
                    Complex64::new(value, 0.0),
                );
            }
        }
        for &(row, column, inductance) in self.mna_inductance_entries {
            for k_idx in 0..s {
                visitor(
                    row * s + k_idx,
                    column * s + k_idx,
                    Complex64::new(0.0, -self.omega(k_idx) * inductance),
                );
            }
        }
        for k_idx in 0..s {
            for network in self.periodic_networks {
                network
                    .try_visit_direct_entries(
                        self.omega(k_idx),
                        self.num_unknowns()
                            .expect("validated periodic MNA dimension remains representable"),
                        |row, column, value| {
                            visitor(row * s + k_idx, column * s + k_idx, value);
                        },
                    )
                    .expect("validated periodic distributed network remains representable");
            }
        }
    }

    /// The entries of the pumped elements: every pair of sidebands of each.
    fn visit_pumped_entries(&self, mut visitor: impl FnMut(usize, usize, Complex64)) {
        for block in self.pumped_blocks() {
            for k_idx in 0..self.num_sidebands {
                self.visit_pumped_equation(block, k_idx, &mut visitor);
            }
        }
    }

    /// Every pumped element, and whether it is a charge's.
    fn pumped_blocks(&self) -> impl Iterator<Item = (&PeriodicSpectrum, bool)> {
        self.g_spectra
            .iter()
            .map(|entry| (entry, false))
            .chain(self.c_spectra.iter().map(|entry| (entry, true)))
    }

    /// One pumped element's entries in its equation at one sideband.
    fn visit_pumped_equation(
        &self,
        (&(i, j, ref spectrum), charge): (&PeriodicSpectrum, bool),
        k_idx: usize,
        mut visitor: impl FnMut(usize, usize, Complex64),
    ) {
        let s = self.num_sidebands;
        let jw = Complex64::new(0.0, self.omega(k_idx));
        for m_idx in 0..s {
            let d = k_idx as i32 - m_idx as i32;
            let Some(&coefficient) = spectrum.get(d.unsigned_abs() as usize) else {
                continue;
            };
            let coefficient = if d >= 0 {
                coefficient
            } else {
                coefficient.conj()
            };
            let coefficient = if charge {
                jw * coefficient
            } else {
                coefficient
            };
            visitor(i * s + k_idx, j * s + m_idx, coefficient);
        }
    }

    /// One entry for every pair of unknowns an element couples, which is all
    /// that [`SidebandReach`] reads.
    fn visit_couplings(&self, visitor: &mut dyn FnMut(usize, usize, Complex64)) {
        let s = self.num_sidebands;
        self.visit_fixed_entries(&mut *visitor);
        for ((row, column, spectrum), _) in self.pumped_blocks() {
            if let Some(&coefficient) = spectrum
                .iter()
                .take(s)
                .find(|&&coefficient| coefficient != Complex64::ZERO)
            {
                visitor(row * s, column * s, coefficient);
            }
        }
    }

    /// The entries that do not vary over the period, one per pair of
    /// unknowns: those that are affine in the frequency, and the others by
    /// their value at every sideband.
    fn diagonal_entries(&self) -> (Vec<AffineEntry>, Vec<SampledEntry>) {
        let n = self.num_nodes;
        let mut affine = BTreeMap::<(usize, usize), (Value, Value)>::new();
        let mut add = |row: usize, column: usize, constant: Value, slope: Value| {
            let sum = affine.entry((row, column)).or_default();
            sum.0 += constant;
            sum.1 += slope;
        };
        for &(i, j, g) in self.g_matrix {
            if i < n && j < n {
                add(i, j, g, 0.0);
            }
        }
        for &(i, j, c) in self.c_matrix {
            if i < n && j < n {
                add(i, j, 0.0, c);
            }
        }
        for (branch_index, branch) in self.mna_branches.iter().enumerate() {
            let unknown = n + branch_index;
            let (_, node_pos, node_neg) = branch.ordinal_and_terminals();
            let reciprocal = !matches!(
                branch,
                ExactMnaBranch::ConstitutivePort { .. } | ExactMnaBranch::AuxiliaryState { .. }
            );
            for (node, sign) in [(node_pos, 1.0), (node_neg, -1.0)] {
                if node > 0 {
                    add(node - 1, unknown, sign, 0.0);
                    if reciprocal {
                        add(unknown, node - 1, sign, 0.0);
                    }
                }
            }
            match branch {
                ExactMnaBranch::Inductor { inductance, .. } => {
                    add(unknown, unknown, 0.0, -*inductance);
                }
                ExactMnaBranch::Resistor {
                    small_signal_resistance,
                    ..
                } => add(unknown, unknown, -*small_signal_resistance, 0.0),
                _ => {}
            }
        }
        for &(row, column, value) in self.mna_static_entries {
            add(row, column, value, 0.0);
        }
        for &(row, column, inductance) in self.mna_inductance_entries {
            add(row, column, 0.0, -inductance);
        }
        let mut sampled = BTreeMap::<(usize, usize), Vec<Complex64>>::new();
        for k_idx in 0..self.num_sidebands {
            let omega = self.omega(k_idx);
            let mut add = |row: usize, column: usize, value: Complex64| {
                sampled
                    .entry((row, column))
                    .or_insert_with(|| vec![Complex64::ZERO; self.num_sidebands])[k_idx] += value;
            };
            for &(i, j, l) in self.l_matrix {
                if i < n && j < n {
                    let admittance = if omega == 0.0 {
                        Complex64::new(inductor_dc_short_admittance(l), 0.0)
                    } else {
                        Complex64::new(0.0, -1.0 / (omega * l))
                    };
                    add(i, j, admittance);
                }
            }
            for network in self.periodic_networks {
                network
                    .try_visit_direct_entries(omega, n + self.mna_branches.len(), &mut add)
                    .expect("validated periodic distributed network remains representable");
            }
        }
        (
            affine
                .into_iter()
                .map(|((row, column), (constant, slope))| AffineEntry {
                    row,
                    column,
                    constant,
                    slope,
                })
                .collect(),
            sampled
                .into_iter()
                .map(|((row, column), values)| SampledEntry {
                    row,
                    column,
                    values,
                })
                .collect(),
        )
    }

    fn apply_impl(&self, input: &[Complex64], transpose: bool) -> Vec<Complex64> {
        let size = self.num_unknowns().unwrap_or(0) * self.num_sidebands;
        debug_assert_eq!(input.len(), size);
        let mut output = vec![Complex64::new(0.0, 0.0); size];
        self.visit_entries(|row, column, value| {
            self.accumulate(&mut output, input, row, column, value, transpose);
        });
        output
    }

    fn apply(&self, input: &[Complex64]) -> Vec<Complex64> {
        self.apply_impl(input, false)
    }

    fn apply_transpose(&self, input: &[Complex64]) -> Vec<Complex64> {
        self.apply_impl(input, true)
    }

    fn to_dense(&self) -> Vec<Vec<Complex64>> {
        let size = self.num_unknowns().unwrap_or(0) * self.num_sidebands;
        let mut dense = vec![vec![Complex64::new(0.0, 0.0); size]; size];
        self.visit_entries(|row, column, value| dense[row][column] += value);
        dense
    }

    /// Materialize only the plain transpose needed by the PNoise adjoint.
    ///
    /// Building `Y` and then copying it into a second `Y^T` allocation doubles
    /// the peak quadratic storage of the small-system recovery path.  Stamping
    /// entries directly at `(column, row)` retains duplicate-stamp summation
    /// while allocating exactly one dense operator.
    fn to_dense_transpose(&self) -> Vec<Vec<Complex64>> {
        let size = self.num_unknowns().unwrap_or(0) * self.num_sidebands;
        let mut transpose = vec![vec![Complex64::new(0.0, 0.0); size]; size];
        self.visit_entries(|row, column, value| transpose[column][row] += value);
        transpose
    }

    /// Every stamp of sideband `k_idx`'s diagonal block, as `(row, column,
    /// value)` over the MNA unknowns, in the order the dense block sums
    /// them: the linear elements at `offset + k*f0` and the time average
    /// (harmonic zero) of every pumped conductance and capacitance. This
    /// block is the per-sideband preconditioner of Feldmann, Melville and
    /// Long (CICC 1996), whichever storage factors it.
    fn try_visit_harmonic_block(
        &self,
        k_idx: usize,
        mut visitor: impl FnMut(usize, usize, Complex64),
    ) -> Result<(), HbError> {
        let node_count = self.num_nodes;
        let n = self.num_unknowns().ok_or_else(|| {
            HbError::InvalidCircuit(
                "periodic preconditioner node and branch count overflows usize".to_string(),
            )
        })?;
        let omega_k = self.omega(k_idx);
        let jw = Complex64::new(0.0, omega_k);
        for &(i, j, g) in self.g_matrix {
            if i < node_count && j < node_count {
                visitor(i, j, Complex64::new(g, 0.0));
            }
        }
        for &(i, j, c) in self.c_matrix {
            if i < node_count && j < node_count {
                visitor(i, j, jw * c);
            }
        }
        for &(i, j, l) in self.l_matrix {
            if i < node_count && j < node_count {
                let admittance = if omega_k == 0.0 {
                    Complex64::new(inductor_dc_short_admittance(l), 0.0)
                } else {
                    Complex64::new(0.0, -1.0 / (omega_k * l))
                };
                visitor(i, j, admittance);
            }
        }
        for &(i, j, ref spectrum) in self.g_spectra {
            if let Some(&coefficient) = spectrum.first() {
                visitor(i, j, coefficient);
            }
        }
        for &(i, j, ref spectrum) in self.c_spectra {
            if let Some(&coefficient) = spectrum.first() {
                visitor(i, j, jw * coefficient);
            }
        }
        let one = Complex64::new(1.0, 0.0);
        for (branch_index, branch) in self.mna_branches.iter().enumerate() {
            let row = node_count + branch_index;
            let (_, node_pos, node_neg) = branch.ordinal_and_terminals();
            let reciprocal = !matches!(
                branch,
                ExactMnaBranch::ConstitutivePort { .. } | ExactMnaBranch::AuxiliaryState { .. }
            );
            if node_pos > 0 {
                visitor(node_pos - 1, row, one);
                if reciprocal {
                    visitor(row, node_pos - 1, one);
                }
            }
            if node_neg > 0 {
                visitor(node_neg - 1, row, -one);
                if reciprocal {
                    visitor(row, node_neg - 1, -one);
                }
            }
            if let ExactMnaBranch::Inductor { inductance, .. } = branch {
                visitor(row, row, -(jw * *inductance));
            }
            if let ExactMnaBranch::Resistor {
                small_signal_resistance,
                ..
            } = branch
            {
                visitor(row, row, -Complex64::new(*small_signal_resistance, 0.0));
            }
        }
        for &(row, column, value) in self.mna_static_entries {
            visitor(row, column, Complex64::new(value, 0.0));
        }
        for &(row, column, inductance) in self.mna_inductance_entries {
            visitor(row, column, -(jw * inductance));
        }
        for network in self.periodic_networks {
            network.try_visit_direct_entries(jw.im, n, |row, column, value| {
                visitor(row, column, value);
            })?;
        }
        Ok(())
    }

    fn try_harmonic_block(&self, k_idx: usize, transpose: bool) -> Result<Vec<Complex64>, HbError> {
        let n = self.num_unknowns().ok_or_else(|| {
            HbError::InvalidCircuit(
                "periodic preconditioner node and branch count overflows usize".to_string(),
            )
        })?;
        let block_entries = n.checked_mul(n).ok_or_else(|| {
            HbError::InvalidCircuit(
                "periodic preconditioner block dimension overflows usize".to_string(),
            )
        })?;
        let mut block = Vec::new();
        block.try_reserve_exact(block_entries).map_err(|error| {
            HbError::InvalidCircuit(format!(
                "periodic preconditioner block allocation failed: {error}"
            ))
        })?;
        block.resize(block_entries, Complex64::new(0.0, 0.0));
        self.try_visit_harmonic_block(k_idx, |row, column, value| {
            if transpose {
                block[column * n + row] += value;
            } else {
                block[row * n + column] += value;
            }
        })?;
        Ok(block)
    }
}

struct PeriodicBlockPreconditioner {
    num_nodes: usize,
    num_sidebands: usize,
    factors: Vec<super::krylov::LuFactors>,
}

impl PeriodicBlockPreconditioner {
    fn try_build(
        operator: &PeriodicConversionOperator<'_>,
        transpose: bool,
    ) -> Result<Self, HbError> {
        let mut factors = Vec::new();
        factors
            .try_reserve_exact(operator.num_sidebands)
            .map_err(|error| {
                HbError::InvalidCircuit(format!(
                    "periodic block-preconditioner allocation failed: {error}"
                ))
            })?;
        for k_idx in 0..operator.num_sidebands {
            let block = operator.try_harmonic_block(k_idx, transpose)?;
            let num_unknowns = operator.num_unknowns().ok_or_else(|| {
                HbError::InvalidCircuit(
                    "periodic preconditioner node and branch count overflows usize".to_string(),
                )
            })?;
            factors.push(super::krylov::LuFactors::factor(block, num_unknowns));
        }
        let num_unknowns = operator.num_unknowns().ok_or_else(|| {
            HbError::InvalidCircuit(
                "periodic preconditioner node and branch count overflows usize".to_string(),
            )
        })?;
        Ok(Self {
            num_nodes: num_unknowns,
            num_sidebands: operator.num_sidebands,
            factors,
        })
    }
}

impl super::krylov::KrylovPreconditioner for PeriodicBlockPreconditioner {
    fn apply(&self, r: &[Complex64]) -> Vec<Complex64> {
        let mut output = r.to_vec();
        let mut block = vec![Complex64::new(0.0, 0.0); self.num_nodes];
        for k_idx in 0..self.num_sidebands {
            for node in 0..self.num_nodes {
                block[node] = r[node * self.num_sidebands + k_idx];
            }
            self.factors[k_idx].solve_in_place(&mut block);
            for node in 0..self.num_nodes {
                output[node * self.num_sidebands + k_idx] = block[node];
            }
        }
        output
    }
}

/// One sideband's block factored sparse as its real equivalent
/// `[Re -Im; Im Re]`, each unknown's real and imaginary parts adjacent, with
/// the scratch its solves reuse.
struct SparseSidebandBlock {
    factors: rspice_matrix::KluSolver,
    rhs: Vec<Value>,
    solution: Vec<Value>,
}

/// The per-sideband block preconditioner with each block factored sparse.
///
/// A dense block holds `n^2` entries per sideband, which confines the dense
/// form to small circuits; a sparse factor holds only the block's fill, so
/// the same time-averaged preconditioner serves a system of any size.
/// Point-Jacobi in its place left GMRES stalled at a few percent on a
/// hard-switching mixer: a voltage-source row has no diagonal to scale by,
/// and the pumped couplings outweigh each diagonal entry.
struct PeriodicSparseBlockPreconditioner {
    num_unknowns: usize,
    num_sidebands: usize,
    blocks: Vec<std::cell::RefCell<SparseSidebandBlock>>,
}

impl PeriodicSparseBlockPreconditioner {
    fn try_build(
        operator: &PeriodicConversionOperator<'_>,
        transpose: bool,
    ) -> Result<Self, HbError> {
        let num_unknowns = operator.num_unknowns().ok_or_else(|| {
            HbError::InvalidCircuit(
                "periodic preconditioner node and branch count overflows usize".to_string(),
            )
        })?;
        let real_size = num_unknowns.checked_mul(2).ok_or_else(|| {
            HbError::InvalidCircuit(
                "periodic preconditioner real-equivalent dimension overflows usize".to_string(),
            )
        })?;
        let allocation = |error: std::collections::TryReserveError| {
            HbError::InvalidCircuit(format!(
                "periodic sparse block-preconditioner allocation failed: {error}"
            ))
        };
        let mut blocks = Vec::new();
        blocks
            .try_reserve_exact(operator.num_sidebands)
            .map_err(allocation)?;
        let mut stamps: Vec<(usize, usize, Complex64)> = Vec::new();
        let mut cells: Vec<(usize, usize, Complex64)> = Vec::new();
        for k_idx in 0..operator.num_sidebands {
            stamps.clear();
            let mut failure = None;
            operator.try_visit_harmonic_block(k_idx, |row, column, value| {
                let (row, column) = if transpose {
                    (column, row)
                } else {
                    (row, column)
                };
                if failure.is_none()
                    && let Err(error) = stamps.try_reserve(1)
                {
                    failure = Some(error);
                }
                if failure.is_none() {
                    stamps.push((row, column, value));
                }
            })?;
            if let Some(error) = failure {
                return Err(allocation(error));
            }
            // Column-major for the factorization; a stable sort keeps each
            // coordinate's stamps in the order they streamed, so each sum
            // rounds as the dense block's does.
            stamps.sort_by_key(|&(row, column, _)| (column, row));
            cells.clear();
            cells.try_reserve(stamps.len()).map_err(allocation)?;
            for &(row, column, value) in &stamps {
                match cells.last_mut() {
                    Some(cell) if cell.0 == row && cell.1 == column => cell.2 += value,
                    _ => cells.push((row, column, Complex64::new(0.0, 0.0) + value)),
                }
            }
            let mut column_starts = Vec::new();
            column_starts
                .try_reserve_exact(real_size + 1)
                .map_err(allocation)?;
            column_starts.push(0);
            let mut rows = Vec::new();
            rows.try_reserve_exact(4 * cells.len())
                .map_err(allocation)?;
            let mut values = Vec::new();
            values
                .try_reserve_exact(4 * cells.len())
                .map_err(allocation)?;
            let mut next = 0;
            for column in 0..num_unknowns {
                let end = next
                    + cells[next..]
                        .iter()
                        .take_while(|cell| cell.1 == column)
                        .count();
                for &(row, _, value) in &cells[next..end] {
                    rows.extend([2 * row, 2 * row + 1]);
                    values.extend([value.re, value.im]);
                }
                column_starts.push(rows.len());
                for &(row, _, value) in &cells[next..end] {
                    rows.extend([2 * row, 2 * row + 1]);
                    values.extend([-value.im, value.re]);
                }
                column_starts.push(rows.len());
                next = end;
            }
            if next != cells.len() {
                return Err(HbError::InvalidCircuit(format!(
                    "periodic preconditioner block {k_idx} has an entry outside its {num_unknowns} unknowns"
                )));
            }
            let mut factors = rspice_matrix::KluSolver::new();
            factors
                .analyze(real_size, &column_starts, &rows)
                .and_then(|()| factors.factor(&values))
                .map_err(|error| {
                    HbError::LinearSolveFailed(format!(
                        "periodic sideband block {k_idx} has no sparse factorization: {error}"
                    ))
                })?;
            let mut rhs = Vec::new();
            rhs.try_reserve_exact(real_size).map_err(allocation)?;
            rhs.resize(real_size, 0.0);
            let mut solution = Vec::new();
            solution.try_reserve_exact(real_size).map_err(allocation)?;
            blocks.push(std::cell::RefCell::new(SparseSidebandBlock {
                factors,
                rhs,
                solution,
            }));
        }
        Ok(Self {
            num_unknowns,
            num_sidebands: operator.num_sidebands,
            blocks,
        })
    }
}

impl super::krylov::KrylovPreconditioner for PeriodicSparseBlockPreconditioner {
    fn apply(&self, residual: &[Complex64]) -> Vec<Complex64> {
        let (n, s) = (self.num_unknowns, self.num_sidebands);
        let mut output = residual.to_vec();
        for (k_idx, block) in self.blocks.iter().enumerate() {
            let mut block = block.borrow_mut();
            let SparseSidebandBlock {
                factors,
                rhs,
                solution,
            } = &mut *block;
            for unknown in 0..n {
                let value = residual[unknown * s + k_idx];
                rhs[2 * unknown] = value.re;
                rhs[2 * unknown + 1] = value.im;
            }
            // A solve that overflows leaves its sideband unscaled: the
            // preconditioner only steers GMRES, and the certificate decides.
            if factors.solve(rhs, solution).is_ok() {
                for unknown in 0..n {
                    output[unknown * s + k_idx] =
                        Complex64::new(solution[2 * unknown], solution[2 * unknown + 1]);
                }
            }
        }
        output
    }
}

struct PeriodicDiagonalPreconditioner {
    inverse_diagonal: Vec<Complex64>,
}

impl PeriodicDiagonalPreconditioner {
    fn try_build(operator: &PeriodicConversionOperator<'_>) -> Result<Self, HbError> {
        let size = operator
            .num_unknowns()
            .ok_or_else(|| {
                HbError::InvalidCircuit(
                    "periodic diagonal-preconditioner node and branch count overflows usize"
                        .to_string(),
                )
            })?
            .checked_mul(operator.num_sidebands)
            .ok_or_else(|| {
                HbError::InvalidCircuit(
                    "periodic diagonal-preconditioner dimension overflows usize".to_string(),
                )
            })?;
        let mut diagonal = Vec::new();
        diagonal.try_reserve_exact(size).map_err(|error| {
            HbError::InvalidCircuit(format!(
                "periodic diagonal-preconditioner allocation failed: {error}"
            ))
        })?;
        diagonal.resize(size, Complex64::new(0.0, 0.0));

        let mut invalid_entry = None;
        operator.visit_entries(|row, column, value| {
            if row >= size || column >= size {
                invalid_entry.get_or_insert((row, column));
            } else if row == column {
                diagonal[row] += value;
            }
        });
        if let Some((row, column)) = invalid_entry {
            return Err(HbError::InvalidCircuit(format!(
                "periodic preconditioner entry ({row}, {column}) is outside its {size}x{size} operator"
            )));
        }
        if let Some((index, value)) = diagonal
            .iter()
            .copied()
            .enumerate()
            .find(|(_, value)| !value.re.is_finite() || !value.im.is_finite())
        {
            return Err(HbError::InvalidCircuit(format!(
                "periodic diagonal-preconditioner entry {index} is non-finite after stamp accumulation ({:+.6e}{:+.6e}j)",
                value.re, value.im
            )));
        }

        let one = Complex64::new(1.0, 0.0);
        for value in &mut diagonal {
            let inverse = if *value == Complex64::new(0.0, 0.0) {
                one
            } else {
                let candidate = one / *value;
                if candidate.re.is_finite() && candidate.im.is_finite() {
                    candidate
                } else {
                    one
                }
            };
            *value = inverse;
        }
        Ok(Self {
            inverse_diagonal: diagonal,
        })
    }
}

impl super::krylov::KrylovPreconditioner for PeriodicDiagonalPreconditioner {
    fn apply(&self, residual: &[Complex64]) -> Vec<Complex64> {
        if residual.len() != self.inverse_diagonal.len() {
            return residual.to_vec();
        }
        residual
            .iter()
            .zip(&self.inverse_diagonal)
            .map(|(&value, &inverse)| {
                let scaled = value * inverse;
                if scaled.re.is_finite() && scaled.im.is_finite() {
                    scaled
                } else {
                    value
                }
            })
            .collect()
    }
}

enum PeriodicPreconditioner {
    Block(PeriodicBlockPreconditioner),
    SparseBlock(PeriodicSparseBlockPreconditioner),
    Diagonal(PeriodicDiagonalPreconditioner),
}

impl PeriodicPreconditioner {
    /// Each sideband's block of the time-averaged operator, factored dense
    /// while the blocks' entries stay under the dense limit and sparse past
    /// it. Point-Jacobi remains only for blocks no sparse factorization
    /// accepts.
    fn build(operator: &PeriodicConversionOperator<'_>, transpose: bool) -> Result<Self, HbError> {
        let block_entries = operator
            .num_unknowns()
            .and_then(|unknowns| unknowns.checked_mul(unknowns))
            .and_then(|per_block| per_block.checked_mul(operator.num_sidebands));
        let dense_entry_limit = super::krylov::KRYLOV_AUTO_THRESHOLD
            .checked_mul(super::krylov::KRYLOV_AUTO_THRESHOLD)
            .ok_or_else(|| {
                HbError::InvalidCircuit(
                    "periodic preconditioner dense-entry limit overflows usize".to_string(),
                )
            })?;
        if block_entries.is_some_and(|entries| entries < dense_entry_limit) {
            return PeriodicBlockPreconditioner::try_build(operator, transpose).map(Self::Block);
        }
        match PeriodicSparseBlockPreconditioner::try_build(operator, transpose) {
            Ok(preconditioner) => Ok(Self::SparseBlock(preconditioner)),
            Err(error) => {
                log::debug!(
                    "periodic sideband blocks were not factored sparse ({error}); \
                     preconditioning by the operator's diagonal instead"
                );
                PeriodicDiagonalPreconditioner::try_build(operator).map(Self::Diagonal)
            }
        }
    }
}

impl super::krylov::KrylovPreconditioner for PeriodicPreconditioner {
    fn apply(&self, residual: &[Complex64]) -> Vec<Complex64> {
        match self {
            Self::Block(preconditioner) => preconditioner.apply(residual),
            Self::SparseBlock(preconditioner) => preconditioner.apply(residual),
            Self::Diagonal(preconditioner) => preconditioner.apply(residual),
        }
    }
}

impl HbSolver {
    pub(super) fn periodic_state_waveforms(
        &mut self,
        state: &HbSolverState,
        context: &str,
    ) -> Result<Vec<Vec<Value>>, HbError> {
        self.validate_nonlinear_device_parameters()?;
        validate_periodic_state(state, self.num_nodes, context)?;
        let mut waveforms = Vec::with_capacity(self.num_nodes);
        for (node, spectrum) in state.x.iter().enumerate() {
            let waveform = self.fft.to_time_domain(spectrum);
            if waveform.len() != self.fft.size() {
                return Err(HbError::InvalidCircuit(format!(
                    "{context} node {node} produced {} time samples, expected {}",
                    waveform.len(),
                    self.fft.size()
                )));
            }
            if let Some((sample, value)) = waveform
                .iter()
                .copied()
                .enumerate()
                .find(|(_, value)| !value.is_finite())
            {
                return Err(HbError::NonFiniteSample(format!(
                    "{context} node {node} time sample {sample} is non-finite ({value})"
                )));
            }
            waveforms.push(waveform);
        }
        Ok(waveforms)
    }

    pub(crate) fn checked_periodic_spectrum(
        &mut self,
        waveform: &[Value],
        harmonic_count: usize,
        context: &str,
    ) -> Result<Vec<Complex64>, HbError> {
        if waveform.len() != self.fft.size() {
            return Err(HbError::InvalidCircuit(format!(
                "{context} has {} samples, expected {}",
                waveform.len(),
                self.fft.size()
            )));
        }
        let max_abs = waveform
            .iter()
            .copied()
            .map(Value::abs)
            .fold(0.0, Value::max);
        // The samples come from a state, so values outside the range the
        // transform can represent are the state's; only a grid of the wrong
        // size is the system's.
        if !max_abs.is_finite() {
            return Err(HbError::NonFiniteSample(format!(
                "{context} contains a non-finite sample"
            )));
        }
        if max_abs == 0.0 {
            return Ok(Vec::new());
        }

        let binary_exponent = libm::ilogb(max_abs);
        let mut normalized = Vec::with_capacity(waveform.len());
        for (sample, &value) in waveform.iter().enumerate() {
            let scaled = libm::scalbn(value, -binary_exponent);
            if !scaled.is_finite() || (value != 0.0 && scaled == 0.0) {
                return Err(HbError::NonFiniteSample(format!(
                    "{context} sample {sample} is not representable at the shared Fourier scale"
                )));
            }
            normalized.push(scaled);
        }

        let mut spectrum = self.fft.to_frequency_domain_n(&normalized, harmonic_count);
        let expected_count = harmonic_count.min((self.fft.size() - 1) / 2) + 1;
        if spectrum.len() != expected_count {
            return Err(HbError::InvalidCircuit(format!(
                "{context} produced {} Fourier coefficients, expected {expected_count}",
                spectrum.len()
            )));
        }
        for (harmonic, coefficient) in spectrum.iter_mut().enumerate() {
            if !complex_is_finite(*coefficient) {
                return Err(HbError::NonFiniteSample(format!(
                    "{context} normalized harmonic {harmonic} is non-finite"
                )));
            }
            let normalized_coefficient = *coefficient;
            coefficient.re = libm::scalbn(coefficient.re, binary_exponent);
            coefficient.im = libm::scalbn(coefficient.im, binary_exponent);
            if !complex_is_finite(*coefficient)
                || (normalized_coefficient.re != 0.0 && coefficient.re == 0.0)
                || (normalized_coefficient.im != 0.0 && coefficient.im == 0.0)
            {
                return Err(HbError::NonFiniteSample(format!(
                    "{context} harmonic {harmonic} is not representable at its physical scale"
                )));
            }
        }
        if spectrum
            .iter()
            .all(|coefficient| *coefficient == Complex64::new(0.0, 0.0))
        {
            return Err(HbError::NonFiniteSample(format!(
                "{context} is nonzero but has no representable retained Fourier coefficient"
            )));
        }
        Ok(spectrum)
    }

    /// Sample the periodic small-signal conductance spectra around the
    /// converged operating point.
    ///
    /// Returns sparse `(i, j, G)` entries where `G[d]` is the d-th Fourier
    /// coefficient of the time-varying conductance stamp g_ij(t); negative
    /// harmonics follow from conjugate symmetry of the real waveform.
    pub(super) fn conductance_spectra(
        &mut self,
        state: &HbSolverState,
        harmonic_count: usize,
        small_signal: bool,
    ) -> Result<Vec<(usize, usize, Vec<Complex64>)>, HbError> {
        let n = self.num_nodes;
        let n_time = self.fft.size();
        let v_time = self.periodic_state_waveforms(state, "periodic conductance evaluation")?;

        // Device Jacobians are sparse.  Keeping only entries that devices
        // actually stamp avoids the previous O(nodes^2 * time-points)
        // tensor, which was the dominant PAC/HB linearization allocation on
        // large sparse circuits.  BTreeMap preserves deterministic ordering.
        let mut g_time: BTreeMap<(usize, usize), Vec<Value>> = BTreeMap::new();

        if !self.nonlinear_devices.is_empty() {
            let mut node_voltages = vec![0.0; n];
            // `t` walks the time axis, which is a column of the per-node
            // waveform table, so there is no one slice to iterate over.
            #[allow(clippy::needless_range_loop)]
            for t in 0..n_time {
                for (voltage, waveform) in node_voltages.iter_mut().zip(&v_time).take(n) {
                    *voltage = waveform[t];
                }
                for (device_index, device) in self.nonlinear_devices.iter().enumerate() {
                    let entries = if small_signal {
                        device.small_signal_jacobian(&node_voltages)
                    } else {
                        device.jacobian(&node_voltages)
                    };
                    for ((i, j), g) in entries {
                        if !g.is_finite() {
                            return Err(HbError::NonFiniteSample(format!(
                                "periodic conductance from {:?} device #{device_index} at ({i}, {j}), time sample {t}, is non-finite",
                                device.device_type
                            )));
                        }
                        if i > n || j > n {
                            return Err(HbError::InvalidCircuit(format!(
                                "periodic conductance from {:?} device #{device_index} uses invalid node pair ({i}, {j}) for a {n}-node solver",
                                device.device_type
                            )));
                        }
                        if i < n && j < n {
                            let sample =
                                &mut g_time.entry((i, j)).or_insert_with(|| vec![0.0; n_time])[t];
                            *sample += g;
                            if !sample.is_finite() {
                                return Err(HbError::NonFiniteSample(format!(
                                    "periodic conductance accumulation at ({i}, {j}), time sample {t}, is non-finite"
                                )));
                            }
                        }
                    }
                }
            }
        }

        let mut spectra = Vec::with_capacity(g_time.len());
        for ((i, j), waveform) in g_time {
            if waveform.iter().all(|value| *value == 0.0) {
                continue;
            }
            let spectrum = self.checked_periodic_spectrum(
                &waveform,
                harmonic_count,
                &format!("periodic conductance at ({i}, {j})"),
            )?;
            spectra.push((i, j, spectrum));
        }
        spectra.extend(self.native_bjt_spectra(state, harmonic_count, false, small_signal)?);
        Ok(spectra)
    }

    /// Periodic small-signal capacitance spectra around the operating
    /// point: sparse `(i, j, C)` entries from the device charge Jacobians,
    /// in the same conventions as `conductance_spectra`.
    pub(super) fn capacitance_spectra(
        &mut self,
        state: &HbSolverState,
        harmonic_count: usize,
        small_signal: bool,
    ) -> Result<Vec<(usize, usize, Vec<Complex64>)>, HbError> {
        let n = self.num_nodes;
        if !self
            .nonlinear_devices
            .iter()
            .any(|d| d.has_charge_storage())
        {
            return self.native_bjt_spectra(state, harmonic_count, true, small_signal);
        }
        let n_time = self.fft.size();
        let v_time = self.periodic_state_waveforms(state, "periodic capacitance evaluation")?;

        let mut c_time: BTreeMap<(usize, usize), Vec<Value>> = BTreeMap::new();
        let mut node_voltages = vec![0.0; n];
        // `t` walks the time axis, which is a column of the per-node waveform
        // table, so there is no one slice to iterate over.
        #[allow(clippy::needless_range_loop)]
        for t in 0..n_time {
            for (voltage, waveform) in node_voltages.iter_mut().zip(&v_time).take(n) {
                *voltage = waveform[t];
            }
            for (device_index, device) in self.nonlinear_devices.iter().enumerate() {
                for ((i, j), c) in device.charge_jacobian(&node_voltages) {
                    if !c.is_finite() {
                        return Err(HbError::NonFiniteSample(format!(
                            "periodic capacitance from {:?} device #{device_index} at ({i}, {j}), time sample {t}, is non-finite",
                            device.device_type
                        )));
                    }
                    if i > n || j > n {
                        return Err(HbError::InvalidCircuit(format!(
                            "periodic capacitance from {:?} device #{device_index} uses invalid node pair ({i}, {j}) for a {n}-node solver",
                            device.device_type
                        )));
                    }
                    if i < n && j < n {
                        let sample =
                            &mut c_time.entry((i, j)).or_insert_with(|| vec![0.0; n_time])[t];
                        *sample += c;
                        if !sample.is_finite() {
                            return Err(HbError::NonFiniteSample(format!(
                                "periodic capacitance accumulation at ({i}, {j}), time sample {t}, is non-finite"
                            )));
                        }
                    }
                }
            }
        }

        let mut spectra = Vec::with_capacity(c_time.len());
        for ((i, j), waveform) in c_time {
            if waveform.iter().all(|value| *value == 0.0) {
                continue;
            }
            let spectrum = self.checked_periodic_spectrum(
                &waveform,
                harmonic_count,
                &format!("periodic capacitance at ({i}, {j})"),
            )?;
            spectra.push((i, j, spectrum));
        }
        spectra.extend(self.native_bjt_spectra(state, harmonic_count, true, small_signal)?);
        Ok(spectra)
    }

    /// The small-signal conductance and capacitance spectra of `state` to
    /// `harmonic_count` harmonics; none for a circuit with nothing pumped.
    ///
    /// Every frequency point and sideband of a periodic small-signal run
    /// linearizes about the same steady state, and building the spectra
    /// evaluates every device at every time sample of the period. So they
    /// are built once and handed out again for as long as the state's
    /// coordinates and the harmonic count are the same to the bit.
    pub(super) fn small_signal_spectra(
        &mut self,
        state: &HbSolverState,
        harmonic_count: usize,
    ) -> Result<std::sync::Arc<SmallSignalSpectra>, HbError> {
        if !self.has_nonlinear_devices() {
            return Ok(std::sync::Arc::default());
        }
        if let Some(kept) = &self.kept_small_signal_spectra
            && kept.holds(state, harmonic_count)
        {
            return Ok(std::sync::Arc::clone(&kept.spectra));
        }
        self.kept_small_signal_spectra = None;
        let spectra = std::sync::Arc::new(SmallSignalSpectra {
            conductance: self.conductance_spectra(state, harmonic_count, true)?,
            capacitance: self.capacitance_spectra(state, harmonic_count, true)?,
            memory: PeriodMemory::default(),
        });
        #[cfg(test)]
        SMALL_SIGNAL_SPECTRA_BUILDS.with(|builds| builds.set(builds.get() + 1));
        self.kept_small_signal_spectra = Some(SmallSignalSpectraCache {
            harmonics: harmonic_count,
            x: state.x.clone(),
            branches: state.mna_branch_currents.clone(),
            junction_bias: state.junction_bias.clone(),
            spectra: std::sync::Arc::clone(&spectra),
        });
        Ok(spectra)
    }

    /// The farthest harmonic one conversion step of this steady state
    /// reaches: the highest at which a pumped conductance or capacitance
    /// coefficient stays above `reltol` times the largest magnitude of its
    /// kind in its own equation. A circuit with nothing pumped converts
    /// nothing and reaches 0.
    pub(crate) fn conversion_reach(
        &mut self,
        state: &HbSolverState,
        reltol: Value,
    ) -> Result<usize, HbError> {
        self.visit_conversion_steps(state, reltol, |_, _, _| {})
    }

    /// Maximum outgoing step for each unknown that can couple across the
    /// edge of a solve. Static entries cannot send a signal out of a band.
    pub(crate) fn conversion_edges(
        &mut self,
        state: &HbSolverState,
        reltol: Value,
        transpose: bool,
    ) -> Result<Vec<(usize, usize)>, HbError> {
        let mut edges = BTreeMap::<usize, usize>::new();
        self.visit_conversion_steps(state, reltol, |row, column, step| {
            let reach = edges
                .entry(if transpose { row } else { column })
                .or_default();
            *reach = (*reach).max(step);
        })?;
        Ok(edges.into_iter().collect())
    }

    fn visit_conversion_steps(
        &mut self,
        state: &HbSolverState,
        reltol: Value,
        mut visit: impl FnMut(usize, usize, usize),
    ) -> Result<usize, HbError> {
        if !self.has_nonlinear_devices() {
            return Ok(0);
        }
        let spectra = self.small_signal_spectra(state, self.num_harmonics)?;
        let (conductance, capacitance) = (&spectra.conductance, &spectra.capacitance);
        let static_conductance = self
            .periodic_g_matrix
            .iter()
            .chain(&self.exact_mna_static_entries)
            .copied()
            .collect::<Vec<_>>();
        let g = visit_conversion_steps(conductance, &static_conductance, reltol, &mut visit);
        let c = visit_conversion_steps(capacitance, &self.c_matrix, reltol, visit);
        Ok(g.max(c))
    }

    /// Solve the sideband-coupled small-signal system at one offset frequency.
    ///
    /// Unknowns are `V[(node, k)]` for k in `[sideband_min, sideband_max]` at
    /// SIGNED absolute frequencies `f_k = offset + k*f0`. Each excitation is
    /// solved against the same admittance matrix; the result is indexed
    /// `[excitation][node][sideband - sideband_min]`.
    #[cfg(test)]
    pub(crate) fn solve_periodic_ac(
        &mut self,
        state: &HbSolverState,
        window: PeriodicSidebandWindow,
        excitations: &[PeriodicAcExcitation],
    ) -> Result<Vec<Vec<Vec<Complex64>>>, HbError> {
        self.solve_periodic_ac_with_branch_voltages(state, window, excitations, &[])
    }

    #[cfg(test)]
    pub(crate) fn solve_periodic_ac_with_branch_voltages(
        &mut self,
        state: &HbSolverState,
        window: PeriodicSidebandWindow,
        excitations: &[PeriodicAcExcitation],
        branch_voltages: &[&[(usize, Complex64)]],
    ) -> Result<Vec<Vec<Vec<Complex64>>>, HbError> {
        let num_nodes = self.num_nodes;
        let num_unknowns = num_nodes
            .checked_add(self.periodic_mna_branches.len())
            .ok_or_else(|| {
                HbError::InvalidCircuit(
                    "PAC result node and branch count overflows usize".to_string(),
                )
            })?;
        let (num_sidebands, expected_size, _) = periodic_sideband_geometry(
            "PAC result reshape",
            num_unknowns,
            window.sideband_min,
            window.sideband_max,
        )?;
        let mut results = Vec::new();
        results
            .try_reserve_exact(excitations.len())
            .map_err(|error| {
                HbError::InvalidCircuit(format!("PAC result-column allocation failed: {error}"))
            })?;
        self.solve_periodic_ac_each_with_branch_voltages(
            state,
            window,
            excitations,
            branch_voltages,
            &crate::abort_signal::NoAbort,
            |_, solution| {
                if solution.len() != expected_size {
                    return Err(HbError::InvalidCircuit(format!(
                        "PAC solution contains {} values; expected {}",
                        solution.len(),
                        expected_size
                    )));
                }
                let mut by_node = Vec::new();
                by_node.try_reserve_exact(num_nodes).map_err(|error| {
                    HbError::InvalidCircuit(format!("PAC node-row allocation failed: {error}"))
                })?;
                for node in 0..num_nodes {
                    let start = node * num_sidebands;
                    let mut sidebands = Vec::new();
                    sidebands
                        .try_reserve_exact(num_sidebands)
                        .map_err(|error| {
                            HbError::InvalidCircuit(format!(
                                "PAC sideband-row allocation failed for node {node}: {error}"
                            ))
                        })?;
                    sidebands.extend_from_slice(&solution[start..start + num_sidebands]);
                    by_node.push(sidebands);
                }
                results.push(by_node);
                Ok(())
            },
        )?;
        Ok(results)
    }

    /// Solve PAC excitation columns one at a time and release each full-node
    /// solution after the caller consumes it. This keeps the engine's
    /// conversion-matrix path at O(nodes * sidebands) temporary storage
    /// instead of retaining O(nodes * sidebands^2) values per frequency.
    #[cfg(test)]
    pub(crate) fn solve_periodic_ac_each(
        &mut self,
        state: &HbSolverState,
        window: PeriodicSidebandWindow,
        excitations: &[PeriodicAcExcitation],
        consume: impl FnMut(usize, Vec<Complex64>) -> Result<(), HbError>,
    ) -> Result<(), HbError> {
        self.solve_periodic_ac_each_with_branch_voltages(
            state,
            window,
            excitations,
            &[],
            &crate::abort_signal::NoAbort,
            consume,
        )
    }

    pub(crate) fn solve_periodic_ac_each_with_branch_voltages(
        &mut self,
        state: &HbSolverState,
        window: PeriodicSidebandWindow,
        excitations: &[PeriodicAcExcitation],
        branch_voltages: &[&[(usize, Complex64)]],
        abort: &dyn AbortSignal,
        mut consume: impl FnMut(usize, Vec<Complex64>) -> Result<(), HbError>,
    ) -> Result<(), HbError> {
        let PeriodicSidebandWindow {
            offset_hz,
            sideband_min,
            sideband_max,
        } = window;
        let n = self.num_nodes;
        let num_unknowns = n
            .checked_add(self.periodic_mna_branches.len())
            .ok_or_else(|| {
                HbError::InvalidCircuit("PAC node and branch count overflows usize".to_string())
            })?;
        let (s, size, span) =
            periodic_sideband_geometry("PAC", num_unknowns, sideband_min, sideband_max)?;
        if size == 0 {
            return Err(HbError::InvalidCircuit(
                "PAC requires at least one circuit unknown".to_string(),
            ));
        }
        if excitations.is_empty() {
            return Err(HbError::InvalidCircuit(
                "PAC requires at least one excitation".to_string(),
            ));
        }
        if !branch_voltages.is_empty() && branch_voltages.len() != excitations.len() {
            return Err(HbError::InvalidCircuit(format!(
                "PAC received {} branch-excitation columns for {} node-excitation columns",
                branch_voltages.len(),
                excitations.len()
            )));
        }

        // Dense direct elimination is still faster for small systems.  Large
        // systems build only sparse spectra and per-sideband preconditioner
        // blocks; the dense matrix is materialized lazily only if GMRES fails.
        let try_krylov = self.config.use_krylov || size >= super::krylov::KRYLOV_AUTO_THRESHOLD;
        let dense = if try_krylov {
            None
        } else {
            Some(self.assemble_conversion_matrix(state, window)?)
        };

        let spectra = if try_krylov {
            self.small_signal_spectra(state, span.max(self.num_harmonics))?
        } else {
            std::sync::Arc::default()
        };
        let operator = PeriodicConversionOperator {
            num_nodes: n,
            num_sidebands: s,
            sideband_min,
            offset_hz,
            fundamental_hz: self.config.fundamental_freq,
            g_matrix: &self.periodic_g_matrix,
            c_matrix: &self.c_matrix,
            l_matrix: &self.l_matrix,
            mna_branches: &self.periodic_mna_branches,
            mna_static_entries: &self.exact_mna_static_entries,
            mna_inductance_entries: &self.exact_mna_inductance_entries,
            periodic_networks: &self.exact_periodic_networks,
            g_spectra: &spectra.conductance,
            c_spectra: &spectra.capacitance,
        };
        operator.validate("PAC")?;
        let restart = super::krylov::bounded_gmres_restart(self.config.gmres_restart, size);
        let wide = try_krylov
            .then(|| WideWindow::new(&operator, None, false, &spectra.memory, restart))
            .flatten();
        let pairwise = try_krylov && wide.is_none();
        let preconditioner = if pairwise {
            Some(PeriodicPreconditioner::build(&operator, false)?)
        } else {
            None
        };
        let reach = pairwise
            .then(|| SidebandReach::new(size, s, false, |visitor| operator.visit_entries(visitor)));
        let mut direct = None;

        for (excitation_index, excitation) in excitations.iter().enumerate() {
            let mut rhs = try_zeroed_complex_values(
                size,
                &format!("PAC right-hand side for excitation {excitation_index}"),
            )?;
            let m_idx = i64::from(excitation.sideband) - i64::from(sideband_min);
            if m_idx < 0 || m_idx >= s as i64 {
                return Err(HbError::InvalidCircuit(format!(
                    "PAC excitation sideband {} outside [{}, {}]",
                    excitation.sideband, sideband_min, sideband_max
                )));
            }
            for &(node, amp) in &excitation.injections {
                if node >= n {
                    return Err(HbError::InvalidCircuit(format!(
                        "PAC excitation at sideband {} references node {node}, outside the {n}-node solver",
                        excitation.sideband
                    )));
                }
                if !complex_is_finite(amp) {
                    return Err(HbError::InvalidCircuit(format!(
                        "PAC excitation at sideband {} has a non-finite injection at node {node} ({:+.6e}{:+.6e}j)",
                        excitation.sideband, amp.re, amp.im
                    )));
                }
                let rhs_index = node * s + m_idx as usize;
                rhs[rhs_index] += amp;
                if !complex_is_finite(rhs[rhs_index]) {
                    return Err(HbError::InvalidCircuit(format!(
                        "PAC excitation at sideband {} overflows while accumulating node {node}",
                        excitation.sideband
                    )));
                }
            }
            if let Some(branch_column) = branch_voltages.get(excitation_index) {
                for &(branch, amplitude) in *branch_column {
                    if branch >= self.periodic_mna_branches.len() {
                        return Err(HbError::InvalidCircuit(format!(
                            "PAC excitation at sideband {} references MNA branch {branch}, outside the {}-branch solver",
                            excitation.sideband,
                            self.periodic_mna_branches.len()
                        )));
                    }
                    if !complex_is_finite(amplitude) {
                        return Err(HbError::InvalidCircuit(format!(
                            "PAC excitation at sideband {} has a non-finite branch voltage on MNA branch {branch} ({:+.6e}{:+.6e}j)",
                            excitation.sideband, amplitude.re, amplitude.im
                        )));
                    }
                    let rhs_index = (n + branch) * s + m_idx as usize;
                    rhs[rhs_index] += amplitude;
                    if !complex_is_finite(rhs[rhs_index]) {
                        return Err(HbError::InvalidCircuit(format!(
                            "PAC excitation at sideband {} overflows while accumulating MNA branch {branch}",
                            excitation.sideband
                        )));
                    }
                }
            }
            if rhs.iter().all(|value| *value == Complex64::new(0.0, 0.0)) {
                return Err(HbError::InvalidCircuit(format!(
                    "PAC excitation at sideband {} has no nonzero in-range injection after terminal cancellation",
                    excitation.sideband
                )));
            }

            let solution = if let Some(wide) = &wide {
                match wide.solve(&rhs, abort)? {
                    Some(solution) => solution,
                    None => Self::solve_periodic_ac_directly(&operator, &rhs, &mut direct)?,
                }
            } else if let Some(preconditioner) = &preconditioner {
                let outcome = super::krylov::gmres(
                    &|input| operator.apply(input),
                    preconditioner,
                    &rhs,
                    restart,
                    6,
                );
                let outcome = refine_krylov_candidate(
                    &|input| operator.apply(input),
                    &|visitor| {
                        operator.visit_entries(|row, column, value| visitor(column, row, value));
                    },
                    preconditioner,
                    &rhs,
                    reach.as_ref(),
                    outcome,
                    restart,
                    abort,
                )?;
                self.qualify_periodic_ac_solution(&operator, &rhs, outcome, &mut direct)?
            } else {
                let matrix = dense.as_ref().ok_or_else(|| {
                    HbError::InvalidCircuit(
                        "PAC direct solve is missing its conversion matrix".to_string(),
                    )
                })?;
                self.solve_complex_linear_system(matrix, &rhs)?
            };

            consume(excitation_index, solution)?;
        }

        Ok(())
    }

    /// Assemble the sideband-coupled small-signal admittance matrix at one
    /// offset frequency: linear elements on the block diagonal at the signed
    /// frequencies `offset + k*f0`, periodic conductance and capacitance
    /// conversion coupling on the Toeplitz off-blocks.
    fn assemble_conversion_matrix(
        &mut self,
        state: &HbSolverState,
        window: PeriodicSidebandWindow,
    ) -> Result<Vec<Vec<Complex64>>, HbError> {
        let PeriodicSidebandWindow {
            offset_hz,
            sideband_min,
            sideband_max,
        } = window;
        let n = self.num_nodes;
        let num_unknowns = n
            .checked_add(self.periodic_mna_branches.len())
            .ok_or_else(|| {
                HbError::InvalidCircuit(
                    "PAC conversion node and branch count overflows usize".to_string(),
                )
            })?;
        let (s, size, span) = periodic_sideband_geometry(
            "PAC conversion assembly",
            num_unknowns,
            sideband_min,
            sideband_max,
        )?;
        if size == 0 {
            return Err(HbError::InvalidCircuit(
                "PAC conversion assembly requires at least one circuit unknown".to_string(),
            ));
        }
        let spectra = self.small_signal_spectra(state, span.max(self.num_harmonics))?;

        let operator = PeriodicConversionOperator {
            num_nodes: n,
            num_sidebands: s,
            sideband_min,
            offset_hz,
            fundamental_hz: self.config.fundamental_freq,
            g_matrix: &self.periodic_g_matrix,
            c_matrix: &self.c_matrix,
            l_matrix: &self.l_matrix,
            mna_branches: &self.periodic_mna_branches,
            mna_static_entries: &self.exact_mna_static_entries,
            mna_inductance_entries: &self.exact_mna_inductance_entries,
            periodic_networks: &self.exact_periodic_networks,
            g_spectra: &spectra.conductance,
            c_spectra: &spectra.capacitance,
        };
        operator.validate("PAC conversion assembly")?;
        Ok(operator.to_dense())
    }

    /// One row of the sideband-coupled admittance system the forward solve
    /// at `window` solves, as `(column, coefficient)` pairs in column order
    /// with every stamp on a column summed. Coordinates are the lifted ones
    /// the solve's solutions use: unknown `u` at sideband index `k` is
    /// `u * sidebands + k`.
    ///
    /// A loop gain reads the row its unit current is injected into, so its
    /// return difference is recovered from the row's other terms rather than
    /// by subtracting a rounded response from one.
    pub(crate) fn periodic_ac_row(
        &mut self,
        state: &HbSolverState,
        window: PeriodicSidebandWindow,
        row: usize,
    ) -> Result<Vec<(usize, Complex64)>, HbError> {
        let n = self.num_nodes;
        let num_unknowns = n
            .checked_add(self.periodic_mna_branches.len())
            .ok_or_else(|| {
                HbError::InvalidCircuit("PAC row node and branch count overflows usize".to_string())
            })?;
        let (s, size, span) = periodic_sideband_geometry(
            "PAC row",
            num_unknowns,
            window.sideband_min,
            window.sideband_max,
        )?;
        if row >= size {
            return Err(HbError::InvalidCircuit(format!(
                "PAC row {row} is outside the {size}-value lifted system"
            )));
        }
        let spectra = self.small_signal_spectra(state, span.max(self.num_harmonics))?;
        let operator = PeriodicConversionOperator {
            num_nodes: n,
            num_sidebands: s,
            sideband_min: window.sideband_min,
            offset_hz: window.offset_hz,
            fundamental_hz: self.config.fundamental_freq,
            g_matrix: &self.periodic_g_matrix,
            c_matrix: &self.c_matrix,
            l_matrix: &self.l_matrix,
            mna_branches: &self.periodic_mna_branches,
            mna_static_entries: &self.exact_mna_static_entries,
            mna_inductance_entries: &self.exact_mna_inductance_entries,
            periodic_networks: &self.exact_periodic_networks,
            g_spectra: &spectra.conductance,
            c_spectra: &spectra.capacitance,
        };
        operator.validate("PAC row")?;
        let mut entries = std::collections::BTreeMap::<usize, Complex64>::new();
        let mut add = |entry_row: usize, column: usize, value: Complex64| {
            if entry_row == row {
                *entries.entry(column).or_default() += value;
            }
        };
        operator.visit_fixed_entries(&mut add);
        for block in operator.pumped_blocks() {
            if block.0.0 == row / s {
                operator.visit_pumped_equation(block, row % s, &mut add);
            }
        }
        Ok(entries.into_iter().collect())
    }

    /// Periodically modulated white-noise PSDs of the registered nonlinear
    /// devices around the converged operating point.
    ///
    /// Each entry is a current-noise source between two nodes whose
    /// time-varying intensity s(t) >= 0 (A^2/Hz) is returned as Fourier
    /// coefficients on the HB grid: shot noise `2q|I(t)|` for junction
    /// currents and channel thermal noise `4kT*gamma*|gm(t)|` for FETs.
    pub(crate) fn device_noise_sources(
        &mut self,
        state: &HbSolverState,
        temperature: Value,
        physical_constants: crate::analysis::noise::PhysicalConstants,
    ) -> Result<Vec<PeriodicNoiseSource>, HbError> {
        let k_b = physical_constants.boltzmann;
        let q_e = physical_constants.electron_charge;
        if !k_b.is_finite() || k_b <= 0.0 || !q_e.is_finite() || q_e <= 0.0 {
            return Err(HbError::InvalidCircuit(format!(
                "periodic noise physical constants must be finite and positive, got k={k_b}, q={q_e}"
            )));
        }
        if self.nonlinear_device_names.len() != self.nonlinear_devices.len()
            || self.nonlinear_noise_temperatures.len() != self.nonlinear_devices.len()
        {
            return Err(HbError::InvalidCircuit(format!(
                "nonlinear periodic-noise metadata is misaligned: {} devices, {} names, {} temperatures",
                self.nonlinear_devices.len(),
                self.nonlinear_device_names.len(),
                self.nonlinear_noise_temperatures.len()
            )));
        }

        let n = self.num_nodes;
        let n_time = self.fft.size();
        let v_time: Vec<Vec<Value>> = (0..n)
            .map(|node| self.fft.to_time_domain(&state.x[node]))
            .collect();

        // Accumulate per-source intensity waveforms keyed by node pair.
        let mut intensities: Vec<(
            (usize, usize),
            String,
            Vec<super::devices::ScaledNonnegative>,
        )> = Vec::new();
        let mut node_voltages = vec![0.0; n];

        for (d_idx, device) in self.nonlinear_devices.iter().enumerate() {
            let device_name = self.nonlinear_device_names.get(d_idx).ok_or_else(|| {
                HbError::InvalidCircuit(format!(
                    "nonlinear device {d_idx} has no aligned contributor name"
                ))
            })?;
            if device_name.trim().is_empty() {
                return Err(HbError::InvalidCircuit(format!(
                    "nonlinear device {d_idx} has an empty periodic-noise contributor name"
                )));
            }
            let temperature_metadata = self
                .nonlinear_noise_temperatures
                .get(d_idx)
                .copied()
                .ok_or_else(|| {
                    HbError::InvalidCircuit(format!(
                        "nonlinear device {d_idx} has no aligned noise-temperature metadata"
                    ))
                })?;
            let Some(source_temperature) = temperature_metadata.resolve(temperature) else {
                continue;
            };
            let temperature_dependent = matches!(
                device.device_type,
                NonlinearDeviceType::Nmos
                    | NonlinearDeviceType::Pmos
                    | NonlinearDeviceType::Njfet
                    | NonlinearDeviceType::Pjfet
                    | NonlinearDeviceType::VoltageSwitch
            );
            if temperature_dependent
                && (!source_temperature.is_finite() || source_temperature <= 0.0)
            {
                return Err(HbError::InvalidCircuit(format!(
                    "periodic noise source '{device_name}' absolute temperature must be finite and positive, got {source_temperature} K"
                )));
            }
            let branches = device.noise_branches();
            if branches.is_empty() {
                continue;
            }
            let base = intensities.len();
            for (b, &(p, q)) in branches.iter().enumerate() {
                let label = format!("{device_name} {}", device.noise_branch_label(b));
                intensities.push((
                    (p, q),
                    label,
                    vec![super::devices::ScaledNonnegative::ZERO; n_time],
                ));
            }
            for t in 0..n_time {
                device.gather_noise_terminals(&v_time, t, &mut node_voltages);
                let values = device
                    .noise_intensities(&node_voltages, source_temperature, q_e, k_b)
                    .map_err(|reason| {
                        HbError::InvalidCircuit(format!(
                            "periodic noise source '{device_name}' is invalid at time sample {t}: {reason}"
                        ))
                    })?;
                if values.len() != branches.len() {
                    return Err(HbError::InvalidCircuit(format!(
                        "periodic noise source '{device_name}' produced {} intensities for {} branches",
                        values.len(),
                        branches.len()
                    )));
                }
                for (b, value) in values.iter().enumerate() {
                    intensities[base + b].2[t] = *value;
                }
            }
        }

        let mut sources = Vec::with_capacity(intensities.len());
        for ((p, q), name, waveform) in intensities {
            if waveform
                .iter()
                .all(|sample| *sample == super::devices::ScaledNonnegative::ZERO)
            {
                continue;
            }
            let (normalized, binary_scale_exponent) = normalize_scaled_noise_waveform(&waveform)
                .map_err(|reason| {
                    HbError::InvalidCircuit(format!(
                        "periodic noise source '{name}' cannot share a safe binary scale: {reason}"
                    ))
                })?;
            let psd = self.fft.to_frequency_domain(&normalized);
            if psd
                .iter()
                .any(|value| !value.re.is_finite() || !value.im.is_finite())
            {
                return Err(HbError::InvalidCircuit(format!(
                    "periodic noise source '{name}' Fourier coefficients are non-finite"
                )));
            }
            sources.push(PeriodicNoiseSource {
                correlated: None,
                name,
                node_pos: p,
                node_neg: q,
                further_rows: Vec::new(),
                psd,
                binary_scale_exponent,
                nport: None,
                flicker: None,
            });
        }
        Ok(sources)
    }

    /// Accept a matrix-free PAC solution only after an independent
    /// componentwise backward-error check.
    ///
    /// The matrix helper certifies a plain transpose. Visiting every PAC
    /// entry at its transposed coordinate therefore certifies the original
    /// forward equation `Y*x=b` without allocating `Y` or `Y^T`. A candidate
    /// the check rejects is recovered by the certified direct solver on `Y`
    /// assembled sparse from the same entries, which `direct` keeps,
    /// factored, for the next excitation.
    fn qualify_periodic_ac_solution(
        &self,
        operator: &PeriodicConversionOperator<'_>,
        rhs: &[Complex64],
        outcome: super::krylov::GmresOutcome,
        direct: &mut Option<crate::solver::ComplexMatrix>,
    ) -> Result<Vec<Complex64>, HbError> {
        let size = rhs.len();
        // The independent certificate, not GMRES's normwise flag, decides. A
        // carried integral's input rows can hold terms 3e7 times a unit
        // stimulus (PSP 102's non-quasi-static charge rates), so rounding
        // alone holds the residual at 1.2e-9 of the stimulus, above GMRES's
        // tolerance, where every equation holds to rounding at its own scale.
        let qualification = rspice_matrix::certify_complex_transpose_solution_by_entry_visitor(
            size,
            size,
            &outcome.solution,
            rhs,
            |visitor| {
                operator.visit_entries(|row, column, value| {
                    visitor(column, row, value);
                });
            },
        );

        match qualification {
            Ok(()) => {
                if self.config.verbose {
                    log::debug!(
                        "PAC matrix-free solve: {} iterations, componentwise certified \
                         (reported normwise relative residual {:.2e})",
                        outcome.iterations,
                        outcome.relative_residual
                    );
                }
                Ok(outcome.solution)
            }
            Err(
                error @ rspice_matrix::SolverError::ConvergenceFailed(_)
                | error @ rspice_matrix::SolverError::InaccurateSolution(_),
            ) => {
                log::debug!(
                    "PAC matrix-free solution was not certified after {} iterations \
                     (reported relative residual {:.2e}: {}); solving the system directly",
                    outcome.iterations,
                    outcome.relative_residual,
                    error
                );
                Self::solve_periodic_ac_directly(operator, rhs, direct)
            }
            Err(error) => Err(HbError::InvalidCircuit(format!(
                "PAC forward {size}x{size} iterative linear solve is uncertified after {} \
                 iterations (reported normwise relative residual {:.3e}): {error}",
                outcome.iterations, outcome.relative_residual
            ))),
        }
    }

    /// Solve the system assembled sparse from the operator's entries, which
    /// `direct` keeps, factored, for the next excitation.
    fn solve_periodic_ac_directly(
        operator: &PeriodicConversionOperator<'_>,
        rhs: &[Complex64],
        direct: &mut Option<crate::solver::ComplexMatrix>,
    ) -> Result<Vec<Complex64>, HbError> {
        let matrix = match direct {
            Some(matrix) => matrix,
            None => direct.insert(Self::assemble_complex_entry_system(
                rhs.len(),
                false,
                |visitor| {
                    operator.visit_entries(|row, column, value| {
                        visitor(row, column, value);
                    })
                },
            )?),
        };
        Self::solve_complex_entry_system(matrix, rhs)
    }

    /// [`Self::solve_periodic_ac_directly`] for the adjoint.
    fn solve_periodic_adjoint_directly(
        operator: &dyn NoiseAdjointOperator,
        rhs: &[Complex64],
        direct: &mut Option<crate::solver::ComplexMatrix>,
    ) -> Result<Vec<Complex64>, HbError> {
        let matrix = match direct {
            Some(matrix) => matrix,
            None => direct.insert(Self::assemble_complex_entry_system(
                rhs.len(),
                true,
                |visitor| operator.visit_noise_entries(visitor),
            )?),
        };
        Self::solve_complex_entry_system(matrix, rhs)
    }

    /// Accept a matrix-free periodic adjoint only after an independent
    /// componentwise backward-error check.
    ///
    /// GMRES reports a normwise residual.  That criterion can hide a failed
    /// low-scale equation beside a well-scaled row, so convergence alone is
    /// not publication evidence.  A candidate the certificate rejects is
    /// recovered by the independently certified direct solver, on the system
    /// assembled sparse from the operator's entries, never densely: a dense
    /// matrix's quadratic allocation is what the matrix-free route avoids.
    /// `direct` keeps that system, factored, for the next channel.
    fn qualify_periodic_noise_adjoint(
        &self,
        operator: &dyn NoiseAdjointOperator,
        rhs: &[Complex64],
        outcome: super::krylov::GmresOutcome,
        direct: &mut Option<crate::solver::ComplexMatrix>,
    ) -> Result<Vec<Complex64>, HbError> {
        let size = rhs.len();
        let qualification = if outcome.converged {
            rspice_matrix::certify_complex_transpose_solution_by_entry_visitor(
                size,
                size,
                &outcome.solution,
                rhs,
                |visitor| {
                    operator.visit_noise_entries(&mut |row, column, value| {
                        visitor(row, column, value);
                    });
                },
            )
        } else {
            Err(rspice_matrix::SolverError::ConvergenceFailed(
                outcome.iterations,
            ))
        };

        match qualification {
            Ok(()) => {
                if self.config.verbose {
                    log::debug!(
                        "Periodic matrix-free adjoint: {} iterations, componentwise certified \
                         (reported normwise relative residual {:.2e})",
                        outcome.iterations,
                        outcome.relative_residual
                    );
                }
                Ok(outcome.solution)
            }
            Err(
                error @ rspice_matrix::SolverError::ConvergenceFailed(_)
                | error @ rspice_matrix::SolverError::InaccurateSolution(_),
            ) => {
                log::debug!(
                    "Periodic matrix-free adjoint was not certified after {} iterations \
                     (reported relative residual {:.2e}: {}); solving the adjoint directly",
                    outcome.iterations,
                    outcome.relative_residual,
                    error
                );
                Self::solve_periodic_adjoint_directly(operator, rhs, direct)
            }
            Err(error) => Err(HbError::InvalidCircuit(format!(
                "Periodic adjoint {size}x{size} iterative linear solve is uncertified after {} \
                 iterations (reported normwise relative residual {:.3e}): {error}",
                outcome.iterations, outcome.relative_residual
            ))),
        }
    }

    /// Per-source output noise power spectral densities (V^2/Hz) at one
    /// offset frequency; the total is the sum (sources are independent).
    ///
    /// One adjoint solve `Y^T a = e_out` gives the transfer from a unit
    /// current injected at every (node, sideband) to the output at the
    /// analysis frequency — `e_out` carries +1 at the positive output node
    /// and -1 at the reference for differential outputs. Each periodically
    /// modulated white source then contributes
    /// `sum_{k,m} A_k conj(A_m) S_{k-m}` with `A_k` the adjoint gain across
    /// its terminals at sideband k and `S_d` the Fourier coefficients of its
    /// intensity (`S_{-d} = conj(S_d)`). Stationary sources reduce to the
    /// textbook folding `S0 * sum_k |A_k|^2`.
    #[cfg(test)]
    pub(crate) fn solve_periodic_noise(
        &mut self,
        state: &HbSolverState,
        window: PeriodicSidebandWindow,
        output_node: usize,
        output_ref: Option<usize>,
        sources: &[PeriodicNoiseSource],
    ) -> Result<Vec<Value>, HbError> {
        self.solve_periodic_noise_at_sideband(state, window, (output_node, output_ref), 0, sources)
    }

    /// Observe a selected output channel of the same conversion matrix.
    #[cfg(test)]
    pub(crate) fn solve_periodic_noise_at_sideband(
        &mut self,
        state: &HbSolverState,
        window: PeriodicSidebandWindow,
        output: (usize, Option<usize>),
        output_sideband: i32,
        sources: &[PeriodicNoiseSource],
    ) -> Result<Vec<Value>, HbError> {
        let outputs = [PeriodicNoiseOutput {
            node_pos: Some(output.0),
            node_neg: output.1,
            sideband: output_sideband,
        }];
        let mut contributions = Vec::with_capacity(sources.len());
        self.solve_periodic_noise_correlations_each(
            state,
            window,
            &outputs,
            sources,
            &NoAbort,
            |_, covariance| {
                contributions.push(covariance[0].re);
                Ok(())
            },
        )?;
        Ok(contributions)
    }
}

/// One row a periodic noise source reaches: `gain + jω·charge` times the
/// source's unit current at the row's own sideband frequency `ω`, `charge`
/// being the weight of the current whose time derivative enters the row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PeriodicNoiseRow {
    pub row: usize,
    pub gain: Value,
    pub charge: Value,
}

/// One current-noise source with independent white and colored mechanisms.
#[derive(Debug, Clone)]
pub struct PeriodicNoiseSource {
    /// Display label for contributor reporting.
    pub name: String,
    /// Terminal the noise current flows into (solver node index; `usize::MAX`
    /// or any out-of-range value means ground).
    pub node_pos: usize,
    /// Terminal the noise current flows out of.
    pub node_neg: usize,
    /// Every further zero-based periodic-state row, node, MNA branch or
    /// operator equation, the same train reaches, weighted relative to the
    /// unit current `psd` describes: a Verilog-A noise contribution whose
    /// current a flow probe also reads, one inside a branch equation, one
    /// inside a `ddt`, or one inside the input of an operator with state. The
    /// injection is the pair's unit current plus these rows; the pair may then
    /// be ground at both ends. Empty for a source that reaches one pair of
    /// node rows.
    pub further_rows: Vec<PeriodicNoiseRow>,
    /// Fourier coefficients of the intensity s(t) >= 0 in A^2/Hz, indexed by
    /// harmonic (c-convention; negative harmonics by conjugation).
    pub psd: Vec<Complex64>,
    /// Shared base-2 exponent applied to the PSD coefficients and flicker
    /// coefficient. This preserves physically representable folded results
    /// when an elementary source density lies outside the direct `f64` range.
    pub binary_scale_exponent: i32,
    /// Independent stationary colored noise multiplied by a real periodic
    /// amplitude, with the resulting inter-sideband correlations retained.
    pub flicker: Option<PeriodicFlickerNoise>,
    /// One shared channel/gate process whose ports and frequency shape vary
    /// over the orbit. Mutually exclusive with the scalar mechanisms above.
    pub correlated: Option<crate::analysis::noise::Bsim4CorrelatedNoiseWaveform>,
    /// A network's stationary noise, correlated across its port branches.
    /// Mutually exclusive with every mechanism above.
    pub nport: Option<PeriodicNPortNoise>,
}

/// The stationary noise of an N-port block: at each sideband frequency the
/// block's own correlation, on its branch rows, of sources independent
/// between sidebands.
#[derive(Debug, Clone)]
pub struct PeriodicNPortNoise {
    pub port: std::sync::Arc<dyn StationaryPortNoise>,
    /// The zero-based periodic-state row of each port's branch, in port order.
    pub rows: Vec<usize>,
    /// The circuit temperature in kelvin.
    pub temperature: Value,
}

/// Independent factors of the covariance on a network's branch equations.
/// An implementation must use the same row scaling as its signal stamp.
pub trait StationaryPortNoise: std::fmt::Debug + Send + Sync {
    fn ports(&self) -> usize;
    fn visit_factors(
        &self,
        frequency: Value,
        temperature: Value,
        visit: &mut dyn FnMut(&[Complex64]),
    ) -> Result<(), &'static str>;
}

impl StationaryPortNoise for crate::device::nport::NPort {
    fn ports(&self) -> usize {
        self.ports()
    }

    fn visit_factors(
        &self,
        frequency: Value,
        temperature: Value,
        visit: &mut dyn FnMut(&[Complex64]),
    ) -> Result<(), &'static str> {
        for factor in self.noise_factors(frequency, temperature)? {
            visit(&factor);
        }
        Ok(())
    }
}

impl StationaryPortNoise for crate::analysis::noise::LineNoise {
    fn ports(&self) -> usize {
        2
    }

    fn visit_factors(
        &self,
        frequency: Value,
        temperature: Value,
        visit: &mut dyn FnMut(&[Complex64]),
    ) -> Result<(), &'static str> {
        for factor in self.factors(frequency, temperature)? {
            visit(&factor.map(Complex64::from));
        }
        Ok(())
    }
}

/// Modulated stationary colored-noise model: i(t) = u(t) n(t), where n has
/// density `coefficient * 2^binary_scale_exponent / |f|^exponent` and the
/// binary exponent belongs to the enclosing [`PeriodicNoiseSource`].
/// Signed modulation follows Coram et al., "Flicker Noise Formulations in
/// Compact Models", IEEE TCAD 39(10), 2020, doi:10.1109/TCAD.2020.2966444.
#[derive(Debug, Clone)]
pub struct PeriodicFlickerNoise {
    pub coefficient: Value,
    pub exponent: Value,
    /// Nonnegative harmonic indices of the real amplitude u(t), c-convention.
    /// Negative harmonics are conjugates; DC must be real. `[1]` represents
    /// an unmodulated source. Signed amplitudes are essential: an intensity
    /// spectrum or the absolute value of the physical modulation is not a
    /// substitute. The caller owns qualification of this finite spectrum.
    pub modulation: Vec<Complex64>,
}

#[cfg(test)]
mod matrix_free_tests {
    use super::*;

    #[test]
    fn white_noise_band_matches_exhaustive_complex_cross_power() {
        let mut seed = 81591_u64;
        let mut sample = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 11) as Value * 2.0_f64.powi(-52) - 1.0
        };
        let mut series = |len| {
            (0..len)
                .map(|_| Complex64::new(sample(), sample()))
                .collect::<Vec<_>>()
        };
        for (n, m) in [(0, 1), (1, 0), (7, 19), (15, 15), (19, 7)] {
            let first = series(n);
            let second = series(m);
            for support in [0, 1, 2, 5, 19, 30] {
                let mut psd = series(support);
                if support > 0 {
                    psd[0] = Complex64::new(2.0, 0.0);
                }
                psd.extend([Complex64::ZERO; 2]);
                for exponent in [-720, 0, 720] {
                    let mut expected = Vec::new();
                    for (k, &a) in first.iter().enumerate() {
                        for (j, &b) in second.iter().enumerate() {
                            if k.abs_diff(j) >= support {
                                continue;
                            }
                            let p = if k >= j {
                                psd[k - j]
                            } else {
                                psd[j - k].conj()
                            };
                            let term = scaled_complex_product3(a, b.conj(), p, exponent).unwrap();
                            expected.push((term.mantissa, term.exponent));
                        }
                    }
                    let mut actual = Vec::new();
                    let count = visit_white_noise_terms(&first, &second, &psd, exponent, |term| {
                        actual.push((term.mantissa, term.exponent));
                        Ok(())
                    })
                    .unwrap();
                    assert_eq!(actual, expected);
                    assert_eq!(count, expected.len());
                    if support == 1 {
                        assert_eq!(count, n.min(m));
                    }
                }
            }
        }
    }

    fn scaled_flicker_density(
        gain: Complex64,
        gain_binary_exponent: i32,
        coefficient: Value,
        coefficient_binary_exponent: i32,
        frequency: Value,
        exponent: Value,
    ) -> Result<Value, &'static str> {
        let term = scaled_flicker_term(
            gain,
            gain_binary_exponent,
            coefficient,
            coefficient_binary_exponent,
            frequency,
            exponent,
        )?;
        materialize_scaled_complex_sum(&[term]).map(|(sum, _)| sum.re)
    }

    struct IdentityPreconditioner;

    impl super::super::krylov::KrylovPreconditioner for IdentityPreconditioner {
        fn apply(&self, residual: &[Complex64]) -> Vec<Complex64> {
            residual.to_vec()
        }
    }

    fn test_operator<'a>(
        g: &'a [(usize, usize, Value)],
        c: &'a [(usize, usize, Value)],
        spectra: &'a [PeriodicSpectrum],
        cap_spectra: &'a [PeriodicSpectrum],
    ) -> PeriodicConversionOperator<'a> {
        PeriodicConversionOperator {
            num_nodes: 2,
            num_sidebands: 5,
            sideband_min: -2,
            offset_hz: 3.0e6,
            fundamental_hz: 1.0e6,
            g_matrix: g,
            c_matrix: c,
            l_matrix: &[],
            mna_branches: &[],
            mna_static_entries: &[],
            mna_inductance_entries: &[],
            periodic_networks: &[],
            g_spectra: spectra,
            c_spectra: cap_spectra,
        }
    }

    fn assert_close(actual: Complex64, expected: Complex64) {
        let scale = actual.norm().max(expected.norm()).max(1.0);
        assert!(
            (actual - expected).norm() <= 2e-12 * scale,
            "actual={actual:?}, expected={expected:?}"
        );
    }

    #[test]
    fn nonlinear_noise_waveform_normalization_is_scaled_and_fail_closed() {
        let exact_subnormal_exponent = 2000 - 1074;
        let waveform = [
            super::devices::ScaledNonnegative::ZERO,
            super::devices::ScaledNonnegative {
                mantissa: 1.5,
                exponent: 2000,
            },
            super::devices::ScaledNonnegative {
                mantissa: 1.0,
                exponent: exact_subnormal_exponent,
            },
        ];
        let (normalized, exponent) = normalize_scaled_noise_waveform(&waveform).unwrap();
        assert_eq!(exponent, 2000);
        assert_eq!(normalized[0], 0.0);
        assert_eq!(normalized[1], 1.5);
        assert_eq!(normalized[2].to_bits(), Value::from_bits(1).to_bits());

        let vanished = [
            super::devices::ScaledNonnegative {
                mantissa: 1.0,
                exponent: 2000,
            },
            super::devices::ScaledNonnegative {
                mantissa: 1.0,
                exponent: 2000 - 1075,
            },
        ];
        assert!(normalize_scaled_noise_waveform(&vanished).is_err());

        let rounded = [
            super::devices::ScaledNonnegative {
                mantissa: 1.0,
                exponent: 2000,
            },
            super::devices::ScaledNonnegative {
                mantissa: 1.5,
                exponent: exact_subnormal_exponent,
            },
        ];
        assert!(normalize_scaled_noise_waveform(&rounded).is_err());

        for invalid in [Value::NAN, -1.0, 0.5, 2.0] {
            assert!(
                normalize_scaled_noise_waveform(&[super::devices::ScaledNonnegative {
                    mantissa: invalid,
                    exponent: 0,
                },])
                .is_err()
            );
        }

        let config = HbConfig::new(1.0e6).with_harmonics(1);
        let mut solver = HbSolver::new(config, 1);
        let maximum_sample = super::devices::ScaledNonnegative {
            mantissa: libm::scalbn(Value::MAX, -1023),
            exponent: 1023,
        };
        let maximum_waveform = vec![maximum_sample; solver.fft.size()];
        let (normalized_maximum, maximum_exponent) =
            normalize_scaled_noise_waveform(&maximum_waveform).unwrap();
        let maximum_spectrum = solver.fft.to_frequency_domain(&normalized_maximum);
        assert!(
            maximum_spectrum
                .iter()
                .all(|value| value.re.is_finite() && value.im.is_finite())
        );
        let reconstructed_dc = libm::scalbn(maximum_spectrum[0].re, maximum_exponent);
        assert_eq!(reconstructed_dc.to_bits(), Value::MAX.to_bits());
        assert!(
            maximum_spectrum
                .iter()
                .skip(1)
                .all(|value| value.norm() <= 16.0 * Value::EPSILON)
        );

        let zero_waveform = vec![super::devices::ScaledNonnegative::ZERO; solver.fft.size()];
        let (normalized_zero, zero_exponent) =
            normalize_scaled_noise_waveform(&zero_waveform).unwrap();
        assert_eq!(zero_exponent, 0);
        assert!(normalized_zero.iter().all(|value| *value == 0.0));
        assert!(
            solver
                .fft
                .to_frequency_domain(&normalized_zero)
                .iter()
                .all(|value| *value == Complex64::new(0.0, 0.0))
        );
    }

    #[test]
    fn nonlinear_noise_temperature_metadata_stays_aligned_and_defaults_to_ambient() {
        let config = HbConfig::new(1.0e6).with_harmonics(1);
        let mut offset_solver = HbSolver::new(config.clone(), 4);
        offset_solver.add_diode(2, 3, 1.0e-14, 1.0);
        offset_solver.add_named_nonlinear_device_with_noise_temperature_offset(
            "Moffset",
            NonlinearDeviceInstance::nmos(0, 1, 2, 3, 0.7, 2.0e-5, 0.04),
            150.0,
        );

        let mut ambient_solver = HbSolver::new(config.clone(), 4);
        ambient_solver.add_diode(2, 3, 1.0e-14, 1.0);
        ambient_solver
            .add_nonlinear_device(NonlinearDeviceInstance::nmos(0, 1, 2, 3, 0.7, 2.0e-5, 0.04));

        let mut state = HbSolverState::new(4, 1);
        state.x[0][0] = Complex64::new(2.0, 0.0);
        state.x[1][0] = Complex64::new(2.0, 0.0);
        let channel_source = |sources: Vec<PeriodicNoiseSource>| {
            sources
                .into_iter()
                .find(|source| source.name.contains("channel thermal"))
                .expect("the MOS source stays aligned after an earlier diode")
        };
        let constants = crate::analysis::noise::PhysicalConstants::CODATA_2018;
        let offset = channel_source(
            offset_solver
                .device_noise_sources(&state, 300.15, constants)
                .unwrap(),
        );
        assert_eq!(offset.name, "Moffset channel thermal");
        let ambient = channel_source(
            ambient_solver
                .device_noise_sources(&state, 450.15, constants)
                .unwrap(),
        );
        assert_eq!(ambient.name, "Nmos#1 channel thermal");
        assert!(
            offset.psd[0].re.is_finite() && offset.psd[0].re > 0.0,
            "offset-temperature MOS source must exercise a nonzero PSD"
        );
        assert!(
            ambient.psd[0].re.is_finite() && ambient.psd[0].re > 0.0,
            "ambient-temperature MOS source must exercise a nonzero PSD"
        );
        assert_eq!(offset.binary_scale_exponent, ambient.binary_scale_exponent);
        assert_eq!(offset.psd, ambient.psd);

        let mut absolute_solver = HbSolver::new(config.clone(), 4);
        absolute_solver.add_diode(2, 3, 1.0e-14, 1.0);
        absolute_solver.add_named_nonlinear_device_with_absolute_noise_temperature(
            "Mabsolute",
            NonlinearDeviceInstance::nmos(0, 1, 2, 3, 0.7, 2.0e-5, 0.04),
            300.15,
        );
        let mut reference_solver = HbSolver::new(config.clone(), 4);
        reference_solver.add_diode(2, 3, 1.0e-14, 1.0);
        reference_solver
            .add_nonlinear_device(NonlinearDeviceInstance::nmos(0, 1, 2, 3, 0.7, 2.0e-5, 0.04));
        let absolute = channel_source(
            absolute_solver
                .device_noise_sources(&state, 1.0e20, constants)
                .expect("absolute TEMP survives an extreme ambient temperature"),
        );
        let reference = channel_source(
            reference_solver
                .device_noise_sources(&state, 300.15, constants)
                .unwrap(),
        );
        assert_eq!(
            absolute.binary_scale_exponent,
            reference.binary_scale_exponent
        );
        assert_eq!(absolute.psd, reference.psd);

        let mut invalid_solver = HbSolver::new(config.clone(), 4);
        invalid_solver.add_named_nonlinear_device_with_noise_temperature_offset(
            "Minvalid",
            NonlinearDeviceInstance::nmos(0, 1, 2, 3, 0.7, 2.0e-5, 0.04),
            -300.15,
        );
        let error = invalid_solver
            .device_noise_sources(&state, 300.15, constants)
            .expect_err("zero absolute channel-noise temperature must fail");
        let message = error.to_string();
        assert!(message.contains("Minvalid") && message.contains("finite and positive"));

        for invalid_offset in [Value::NAN, Value::INFINITY, Value::NEG_INFINITY] {
            let mut invalid_solver = HbSolver::new(config.clone(), 4);
            invalid_solver.add_named_nonlinear_device_with_noise_temperature_offset(
                "Mnonfinite",
                NonlinearDeviceInstance::nmos(0, 1, 2, 3, 0.7, 2.0e-5, 0.04),
                invalid_offset,
            );
            let error = invalid_solver
                .device_noise_sources(&state, 300.15, constants)
                .expect_err("non-finite channel-noise temperature must fail");
            assert!(error.to_string().contains("finite and positive"));
        }
    }

    fn physical_density(source: &PeriodicNoiseSource) -> Value {
        libm::scalbn(source.psd[0].re, source.binary_scale_exponent)
    }

    #[test]
    fn nonlinear_noise_catalog_retains_authored_junction_sources_and_omits_exact_zero() {
        let constants = crate::analysis::noise::PhysicalConstants::CODATA_2018;
        let config = HbConfig::new(1.0e6).with_harmonics(1);
        let mut solver = HbSolver::new(config.clone(), 4);
        let vt = 0.02585;
        let source_is = 1.0e-14;
        let drain_is = 2.0e-14;
        solver.add_named_nonlinear_device(
            "Mauthored",
            NonlinearDeviceInstance::nmos(0, 1, 2, 3, 1.0, 0.0, 0.0)
                .with_thermal_voltage(vt)
                .with_bulk_junctions(
                    DepletionCap::none(),
                    DepletionCap::none(),
                    source_is,
                    drain_is,
                ),
        );
        let mut state = HbSolverState::new(4, 1);
        state.x[3][0] = Complex64::new(0.1, 0.0);
        let sources = solver
            .device_noise_sources(&state, 300.15, constants)
            .expect("MOS junction source catalog builds");
        assert_eq!(sources.len(), 2, "the exact-zero channel source is omitted");
        let expected_current_factor = (0.1 / vt).exp() - 1.0;
        for (label, saturation_current) in [
            ("Mauthored source-bulk shot", source_is),
            ("Mauthored drain-bulk shot", drain_is),
        ] {
            let source = sources
                .iter()
                .find(|source| source.name == label)
                .unwrap_or_else(|| panic!("missing authored source {label}: {sources:?}"));
            let expected =
                2.0 * constants.electron_charge * saturation_current * expected_current_factor;
            let actual = physical_density(source);
            assert!((actual - expected).abs() <= 16.0 * Value::EPSILON * expected);
        }
        let xyce_sources = solver
            .device_noise_sources(
                &state,
                300.15,
                crate::analysis::noise::PhysicalConstants::XYCE_7_10,
            )
            .expect("the dialect-specific charge constant remains accepted");
        let xyce_source = xyce_sources
            .iter()
            .find(|source| source.name == "Mauthored source-bulk shot")
            .expect("the Xyce source-bulk contributor remains present");
        let xyce_expected = 2.0
            * crate::analysis::noise::PhysicalConstants::XYCE_7_10.electron_charge
            * source_is
            * expected_current_factor;
        let xyce_actual = physical_density(xyce_source);
        assert!(
            (xyce_actual - xyce_expected).abs() <= 16.0 * Value::EPSILON * xyce_expected,
            "junction shot noise must use the configured dialect's q"
        );

        let mut jfet_solver = HbSolver::new(config.clone(), 3);
        let gate_is = 3.0e-14;
        jfet_solver.add_named_nonlinear_device(
            "Jauthored",
            NonlinearDeviceInstance::njfet(0, 1, 2, 1.0, 0.0, 0.0, gate_is)
                .with_thermal_voltage(vt),
        );
        let mut jfet_state = HbSolverState::new(3, 1);
        jfet_state.x[1][0] = Complex64::new(0.1, 0.0);
        let sources = jfet_solver
            .device_noise_sources(&jfet_state, 300.15, constants)
            .expect("JFET junction source catalog builds");
        assert_eq!(sources.len(), 2, "the exact-zero channel source is omitted");
        let expected = 2.0 * constants.electron_charge * gate_is * expected_current_factor;
        for label in ["Jauthored gate-source shot", "Jauthored gate-drain shot"] {
            let source = sources
                .iter()
                .find(|source| source.name == label)
                .unwrap_or_else(|| panic!("missing authored source {label}: {sources:?}"));
            let actual = physical_density(source);
            assert!((actual - expected).abs() <= 16.0 * Value::EPSILON * expected);
        }

        let mut zero_solver = HbSolver::new(config, 4);
        zero_solver.add_named_nonlinear_device(
            "Mzero",
            NonlinearDeviceInstance::nmos(0, 1, 2, 3, 1.0, 0.0, 0.0).with_bulk_junctions(
                DepletionCap::none(),
                DepletionCap::none(),
                0.0,
                0.0,
            ),
        );
        assert!(
            zero_solver
                .device_noise_sources(&HbSolverState::new(4, 1), 300.15, constants)
                .expect("exact-zero mechanisms are valid")
                .is_empty(),
            "disabled channel and junction mechanisms must not publish zero contributors"
        );
    }

    #[test]
    fn nonlinear_noise_catalog_rejects_misaligned_names() {
        let config = HbConfig::new(1.0e6).with_harmonics(1);
        let mut solver = HbSolver::new(config, 2);
        solver.add_diode(0, 1, 1.0e-14, 1.0);
        solver.nonlinear_device_names.clear();
        let error = solver
            .device_noise_sources(
                &HbSolverState::new(2, 1),
                300.15,
                crate::analysis::noise::PhysicalConstants::CODATA_2018,
            )
            .expect_err("misaligned contributor identity must fail before sampling");
        assert!(error.to_string().contains("metadata is misaligned"));
    }

    #[test]
    fn periodic_noise_rejects_invalid_source_densities_instead_of_zero_filling() {
        let config = HbConfig::new(1.0e6).with_harmonics(1);
        let mut solver = HbSolver::new(config, 1);
        solver.add_conductance(0, 0, 1.0);
        let state = HbSolverState::new(1, 1);
        let invalid_source = |density| PeriodicNoiseSource {
            correlated: None,
            name: "invalid source".to_string(),
            node_pos: 0,
            node_neg: usize::MAX,
            further_rows: Vec::new(),
            psd: vec![Complex64::new(density, 0.0)],
            binary_scale_exponent: 0,
            nport: None,
            flicker: None,
        };

        let non_finite = solver
            .solve_periodic_noise(
                &state,
                PeriodicSidebandWindow {
                    offset_hz: 1.0e3,
                    sideband_min: 0,
                    sideband_max: 0,
                },
                0,
                None,
                &[invalid_source(Value::NAN)],
            )
            .expect_err("NaN source density must fail closed");
        assert!(non_finite.to_string().contains("non-finite"));

        let negative = solver
            .solve_periodic_noise(
                &state,
                PeriodicSidebandWindow {
                    offset_hz: 1.0e3,
                    sideband_min: 0,
                    sideband_max: 0,
                },
                0,
                None,
                &[invalid_source(-1.0)],
            )
            .expect_err("negative source density must not be clamped to zero");
        assert!(negative.to_string().contains("invalid DC"));

        for (source, expected) in [
            (
                PeriodicNoiseSource {
                    correlated: None,
                    name: "infinite source".to_string(),
                    node_pos: 0,
                    node_neg: usize::MAX,
                    further_rows: Vec::new(),
                    psd: vec![Complex64::new(Value::INFINITY, 0.0)],
                    binary_scale_exponent: 0,
                    nport: None,
                    flicker: None,
                },
                "non-finite",
            ),
            (
                PeriodicNoiseSource {
                    correlated: None,
                    name: "complex DC source".to_string(),
                    node_pos: 0,
                    node_neg: usize::MAX,
                    further_rows: Vec::new(),
                    psd: vec![Complex64::new(1.0, 1.0)],
                    binary_scale_exponent: 0,
                    nport: None,
                    flicker: None,
                },
                "invalid DC",
            ),
            (
                PeriodicNoiseSource {
                    correlated: None,
                    name: "empty source".to_string(),
                    node_pos: 0,
                    node_neg: usize::MAX,
                    further_rows: Vec::new(),
                    psd: Vec::new(),
                    binary_scale_exponent: 0,
                    nport: None,
                    flicker: None,
                },
                "no periodic PSD",
            ),
            (
                PeriodicNoiseSource {
                    correlated: None,
                    name: "invalid flicker source".to_string(),
                    node_pos: 0,
                    node_neg: usize::MAX,
                    further_rows: Vec::new(),
                    psd: vec![Complex64::new(0.0, 0.0)],
                    binary_scale_exponent: 0,
                    nport: None,
                    flicker: Some(PeriodicFlickerNoise {
                        coefficient: Value::NAN,
                        exponent: 1.0,
                        modulation: vec![Complex64::new(1.0, 0.0)],
                    }),
                },
                "invalid flicker",
            ),
        ] {
            let error = solver
                .solve_periodic_noise(
                    &state,
                    PeriodicSidebandWindow {
                        offset_hz: 1.0e3,
                        sideband_min: 0,
                        sideband_max: 0,
                    },
                    0,
                    None,
                    &[source],
                )
                .expect_err("invalid source evidence must fail closed");
            assert!(
                error.to_string().contains(expected),
                "unexpected error: {error}"
            );
        }

        for density in [0.0, 1.0] {
            let valid = solver
                .solve_periodic_noise(
                    &state,
                    PeriodicSidebandWindow {
                        offset_hz: 1.0e3,
                        sideband_min: 0,
                        sideband_max: 0,
                    },
                    0,
                    None,
                    &[invalid_source(density)],
                )
                .expect("finite non-negative DC density remains valid");
            assert_eq!(valid, vec![density]);
        }

        let flicker = PeriodicNoiseSource {
            correlated: None,
            name: "flicker source".to_string(),
            node_pos: 0,
            node_neg: usize::MAX,
            further_rows: Vec::new(),
            psd: vec![Complex64::new(0.0, 0.0)],
            binary_scale_exponent: 0,
            nport: None,
            flicker: Some(PeriodicFlickerNoise {
                coefficient: 1.0,
                exponent: 1.0,
                modulation: vec![Complex64::new(1.0, 0.0)],
            }),
        };
        for modulation in [
            Vec::new(),
            vec![Complex64::new(1.0, 0.1)],
            vec![Complex64::new(1.0, 0.0), Complex64::new(Value::NAN, 0.0)],
        ] {
            let mut invalid = flicker.clone();
            invalid.flicker.as_mut().unwrap().modulation = modulation;
            let error = solver
                .solve_periodic_noise(
                    &state,
                    PeriodicSidebandWindow {
                        offset_hz: 1.0,
                        sideband_min: 0,
                        sideband_max: 0,
                    },
                    0,
                    None,
                    &[invalid],
                )
                .unwrap_err();
            assert!(error.to_string().contains("invalid flicker modulation"));
        }
        let singular = solver
            .solve_periodic_noise(
                &state,
                PeriodicSidebandWindow {
                    offset_hz: 0.0,
                    sideband_min: 0,
                    sideband_max: 0,
                },
                0,
                None,
                std::slice::from_ref(&flicker),
            )
            .expect_err("1/f noise at an exact zero-frequency sideband is singular");
        assert!(singular.to_string().contains("singular 1/f"));

        let below_legacy_floor = solver
            .solve_periodic_noise(
                &state,
                PeriodicSidebandWindow {
                    offset_hz: 1.0e-6,
                    sideband_min: 0,
                    sideband_max: 0,
                },
                0,
                None,
                &[flicker],
            )
            .expect("nonzero sub-millihertz flicker density remains physical");
        assert!((below_legacy_floor[0] - 1.0e6).abs() <= 4.0 * Value::EPSILON * 1.0e6);
    }

    #[test]
    fn periodic_flicker_modulation_retains_translation_outside_the_circuit_window() {
        let mut solver = HbSolver::new(HbConfig::new(1.0).with_harmonics(1), 1);
        solver.add_conductance(0, 0, 1.0);
        let state = HbSolverState::new(1, 1);
        // u(t)=cos(2*pi*t+phase). An LTI unit impedance must see
        // [S(f-1)+S(f+1)]/4, even with just the output sideband retained.
        for phase in [0.0, 0.7] {
            for exponent in [0.0, 1.0, 1.5] {
                let source = PeriodicNoiseSource {
                    correlated: None,
                    name: "signed sinusoidal flicker".into(),
                    node_pos: 0,
                    node_neg: usize::MAX,
                    further_rows: Vec::new(),
                    psd: vec![Complex64::default()],
                    binary_scale_exponent: 0,
                    nport: None,
                    flicker: Some(PeriodicFlickerNoise {
                        coefficient: 1.0,
                        exponent,
                        modulation: vec![Complex64::default(), Complex64::from_polar(0.5, phase)],
                    }),
                };
                for offset in [0.0_f64, 0.25, 1.25] {
                    let expected = 0.25
                        * ((offset - 1.0).abs().powf(-exponent) + (offset + 1.0).powf(-exponent));
                    for sidebands in [0, 2] {
                        let actual = solver
                            .solve_periodic_noise(
                                &state,
                                PeriodicSidebandWindow {
                                    offset_hz: offset,
                                    sideband_min: -sidebands,
                                    sideband_max: sidebands,
                                },
                                0,
                                None,
                                std::slice::from_ref(&source),
                            )
                            .unwrap()[0];
                        assert!(
                            (actual / expected - 1.0).abs() < 2e-14,
                            "phase={phase}, EF={exponent}, f={offset}, K={sidebands}: {actual} vs {expected}"
                        );
                    }
                }
                if exponent > 0.0 {
                    let error = solver
                        .solve_periodic_noise(
                            &state,
                            PeriodicSidebandWindow {
                                offset_hz: 1.0,
                                sideband_min: 0,
                                sideband_max: 0,
                            },
                            0,
                            None,
                            std::slice::from_ref(&source),
                        )
                        .unwrap_err();
                    assert!(error.to_string().contains("singular 1/f"));
                }
            }
        }
    }

    #[test]
    fn periodic_flicker_modulation_preserves_correlated_cancellation_and_phase() {
        // A=[1,j], u=[1,j] produce B=[j,0,0,1] at m=-1..2.
        // Summing independent modulated-sideband powers would instead give 6.
        for phase in [0.0, std::f64::consts::FRAC_PI_2] {
            let rotation = Complex64::from_polar(1.0, phase);
            let gains = [
                Complex64::new(1.0, 0.0),
                Complex64::new(0.0, 1.0) * rotation.conj(),
            ];
            let modulation = [
                Complex64::new(1.0, 0.0),
                Complex64::new(0.0, 1.0) * rotation,
            ];
            let mut total = 0.0;
            for (m, expected) in [(-1, 1.0), (0, 0.0), (1, 0.0), (2, 1.0)] {
                let gain = modulated_noise_gain(&gains, &modulation, m).unwrap();
                let power =
                    scaled_flicker_density(gain.mantissa, gain.exponent, 1.0, 0, 1.0, 0.0).unwrap();
                assert!((power - expected).abs() < 1e-28);
                total += power;
            }
            // u(t)^2 has c-coefficients [3,2j,-1]. Compare to the existing
            // independent intensity-based white-noise covariance contraction.
            let intensity = [
                Complex64::new(3.0, 0.0),
                Complex64::new(0.0, 2.0) * rotation,
                -rotation * rotation,
            ];
            let mut white_terms = Vec::new();
            visit_white_noise_terms(&gains, &gains, &intensity, 0, |term| {
                white_terms.push(term);
                Ok(())
            })
            .unwrap();
            let white = materialize_scaled_complex_sum(&white_terms).unwrap().0;
            assert!((white.re - total).abs() < 1e-14);
            assert_eq!(white.im, 0.0);
        }
    }

    #[test]
    fn periodic_flicker_modulation_preserves_scaled_transfer_range() {
        for exponent in [-800, 800] {
            let value = Complex64::new(libm::scalbn(1.0, exponent), 0.0);
            let gain = modulated_noise_gain(&[value], &[value], 0).unwrap();
            assert_eq!(
                scaled_flicker_density(gain.mantissa, gain.exponent, 1.0, -4 * exponent, 1.0, 0.0),
                Ok(1.0)
            );
        }
    }

    #[test]
    fn periodic_flicker_modulation_does_not_erase_small_complex_components() {
        let large = libm::scalbn(1.0, 800);
        for rotation in [Complex64::new(1.0, 0.0), Complex64::new(0.0, 1.0)] {
            for small in [libm::scalbn(1.0, -800), libm::scalbn(3.0, -275)] {
                let gains = [
                    Complex64::new(large, small) * rotation,
                    Complex64::new(-large, small) * rotation,
                ];
                let error = modulated_noise_gain(&gains, &[Complex64::new(1.0, 0.0); 2], 0)
                    .expect_err("normalization cannot discard the nonzero cancellation residue");
                assert!(error.contains("nonzero term component"));
            }
            // The boundary that still aligns exactly remains supported: the
            // tiny components become minimum subnormals at the common scale.
            let small = libm::scalbn(1.0, -274);
            let gains = [
                Complex64::new(large, small) * rotation,
                Complex64::new(-large, small) * rotation,
            ];
            let gain = modulated_noise_gain(&gains, &[Complex64::new(1.0, 0.0); 2], 0)
                .expect("exact subnormal alignment preserves the cancellation residue");
            let (physical, _) = materialize_scaled_complex_sum(&[gain]).unwrap();
            assert_eq!(physical, Complex64::new(0.0, 2.0 * small) * rotation);
        }
    }

    #[test]
    fn periodic_flicker_density_preserves_logarithmic_cancellation() {
        let mut solver = HbSolver::new(HbConfig::new(1e6).with_harmonics(1), 1);
        solver.add_conductance(0, 0, 1.0);
        let state = HbSolverState::new(1, 1);
        // Independent 400-digit evaluations of the exact binary64 inputs.
        for (frequency, exponent, expected) in [
            (1.0009765625, 1524990908902.3088, 1.000000059050876),
            (1.0000009536743164, 1560829435575521.8, 0.9999998717065953),
            (1.0000000009313226, 1.598288580650332e18, 1.00000004937079),
            (1.0000000000009095, 1.636647505824561e21, 0.9999998444843693),
            (1.0000000000000009, 1.675927045963589e24, 0.9999999974867314),
        ] {
            let source = PeriodicNoiseSource {
                correlated: None,
                name: "cancelling flicker".into(),
                node_pos: 0,
                node_neg: usize::MAX,
                further_rows: Vec::new(),
                psd: vec![Complex64::default()],
                binary_scale_exponent: i32::MAX,
                nport: None,
                flicker: Some(PeriodicFlickerNoise {
                    coefficient: 1.0,
                    exponent,
                    modulation: vec![Complex64::new(1.0, 0.0)],
                }),
            };
            let actual = solver
                .solve_periodic_noise(
                    &state,
                    PeriodicSidebandWindow {
                        offset_hz: frequency,
                        sideband_min: 0,
                        sideband_max: 0,
                    },
                    0,
                    None,
                    &[source],
                )
                .unwrap();
            assert!((actual[0] / expected - 1.0).abs() < 4.0 * Value::EPSILON);
        }
        for (gain, scale, exponent) in [
            (
                libm::scalbn(1.0, 1000),
                i32::MAX,
                Value::from(i32::MAX) + 2000.0,
            ),
            (
                Value::from_bits(1),
                i32::MIN,
                Value::from(i32::MIN) - 2148.0,
            ),
        ] {
            assert_eq!(
                scaled_flicker_density(Complex64::new(gain, 0.0), 0, 1.0, scale, 2.0, exponent),
                Ok(1.0)
            );
        }
        // A density below the binary64 range rounds to zero; one above it is
        // refused.
        assert_eq!(
            scaled_flicker_density(Complex64::new(1.0, 0.0), 0, 1.0, i32::MIN, 1.0, 0.0),
            Ok(0.0)
        );
        assert!(
            scaled_flicker_density(Complex64::new(1.0, 0.0), 0, 1.0, i32::MAX, 1.0, 0.0).is_err()
        );
    }

    #[test]
    fn periodic_noise_term_materialization_preserves_representable_extremes() {
        let materialize_product = |first, second, third, exponent| {
            let term = scaled_complex_product3(first, second, third, exponent)
                .expect("scaled white-noise product remains valid");
            materialize_scaled_complex_sum(&[term])
                .expect("scaled white-noise product remains representable")
                .0
        };
        let large_white = materialize_product(
            Complex64::new(1.0e200, 0.0),
            Complex64::new(1.0e200, 0.0),
            Complex64::new(1.0e-200, 0.0),
            0,
        );
        assert!((large_white.re - 1.0e200).abs() <= 8.0 * Value::EPSILON * 1.0e200);
        assert_eq!(large_white.im, 0.0);

        let small_white = materialize_product(
            Complex64::new(1.0e-200, 0.0),
            Complex64::new(1.0e-200, 0.0),
            Complex64::new(1.0e200, 0.0),
            0,
        );
        assert!((small_white.re - 1.0e-200).abs() <= 8.0 * Value::EPSILON * 1.0e-200);

        let externally_scaled = materialize_product(
            Complex64::new(libm::scalbn(1.0, 500), 0.0),
            Complex64::new(libm::scalbn(1.0, 500), 0.0),
            Complex64::new(1.0, 0.0),
            -1100,
        );
        assert_eq!(
            externally_scaled,
            Complex64::new(libm::scalbn(1.0, -100), 0.0)
        );

        let folded =
            scaled_flicker_density(Complex64::new(1.0e-100, 0.0), 0, 1.0e-200, 0, 1.0e-200, 2.0)
                .expect("scaled flicker product and ratio remain representable");
        assert!((folded - 1.0).abs() <= 2.0e-12, "got {folded:.16e}");

        let maximum = Value::MAX;
        let maximum_mantissa = libm::scalbn(maximum, -1023);
        let extreme_gain = scaled_flicker_density(
            Complex64::new(maximum, maximum),
            0,
            libm::scalbn(1.0, -1022),
            0,
            libm::scalbn(1.0, 500),
            2.0,
        )
        .expect("finite complex components need not have a materialized finite norm");
        let expected = maximum_mantissa * maximum_mantissa * libm::scalbn(1.0, 25);
        assert!((extreme_gain - expected).abs() <= 2.0e-12 * expected);
    }

    #[test]
    fn white_noise_terms_are_rounded_only_after_the_complete_sum() {
        let below_range_term = ScaledComplex {
            mantissa: Complex64::new(1.5, 0.0),
            exponent: -1075,
        };
        let (sum, absolute_sum) = materialize_scaled_complex_sum(&[below_range_term; 3]).unwrap();
        assert_eq!(sum.re.to_bits(), Value::from_bits(2).to_bits());
        assert_eq!(sum.im, 0.0);
        assert_eq!(absolute_sum.to_bits(), Value::from_bits(2).to_bits());
    }

    #[test]
    fn periodic_noise_combines_white_and_flicker_before_materialization() {
        let mut solver = HbSolver::new(HbConfig::new(1.0).with_harmonics(1), 1);
        solver.add_conductance(0, 0, 2.0);
        let state = HbSolverState::new(1, 1);
        let source = PeriodicNoiseSource {
            correlated: None,
            name: "joint source".into(),
            node_pos: 0,
            node_neg: usize::MAX,
            further_rows: Vec::new(),
            psd: vec![Complex64::new(1.0, 0.0)],
            binary_scale_exponent: -1073,
            nport: None,
            flicker: Some(PeriodicFlickerNoise {
                coefficient: 1.0,
                exponent: 0.0,
                modulation: vec![Complex64::new(1.0, 0.0)],
            }),
        };
        let actual = solver
            .solve_periodic_noise(
                &state,
                PeriodicSidebandWindow {
                    offset_hz: 0.25,
                    sideband_min: 0,
                    sideband_max: 0,
                },
                0,
                None,
                &[source],
            )
            .unwrap()[0];
        // Each independent mechanism contributes 2^-1073 / 2^2 = 2^-1075.
        assert_eq!(actual.to_bits(), Value::from_bits(1).to_bits());
    }

    #[test]
    fn conversion_operator_forward_and_plain_transpose_match_dense() {
        let g = vec![(0, 0, 10.0), (0, 1, -1.0), (1, 0, -0.5), (1, 1, 8.0)];
        let c = vec![(0, 0, 2e-12), (1, 1, 3e-12)];
        let spectra = vec![
            (
                0,
                0,
                vec![
                    Complex64::new(0.7, 0.0),
                    Complex64::new(0.03, -0.02),
                    Complex64::new(-0.01, 0.005),
                    Complex64::new(0.004, 0.002),
                    Complex64::new(0.001, -0.001),
                ],
            ),
            (
                1,
                0,
                vec![
                    Complex64::new(-0.2, 0.0),
                    Complex64::new(0.01, 0.015),
                    Complex64::new(0.003, -0.002),
                    Complex64::new(0.0, 0.001),
                    Complex64::new(-0.0005, 0.0),
                ],
            ),
        ];
        let cap_spectra = vec![(
            1,
            1,
            vec![
                Complex64::new(1.5e-12, 0.0),
                Complex64::new(0.1e-12, -0.05e-12),
                Complex64::new(0.02e-12, 0.01e-12),
                Complex64::new(0.0, 0.005e-12),
                Complex64::new(0.0, 0.0),
            ],
        )];
        let branches = [
            ExactMnaBranch::Inductor {
                branch_ordinal: 1,
                node_pos: 1,
                node_neg: 0,
                inductance: 2.0e-6,
            },
            ExactMnaBranch::Inductor {
                branch_ordinal: 2,
                node_pos: 2,
                node_neg: 0,
                inductance: 1.0e-6,
            },
        ];
        let mutual_entries = [(2, 3, 0.5e-6), (3, 2, 0.5e-6)];
        let operator = PeriodicConversionOperator {
            num_nodes: 2,
            num_sidebands: 5,
            sideband_min: -2,
            offset_hz: 3.0e6,
            fundamental_hz: 1.0e6,
            g_matrix: &g,
            c_matrix: &c,
            l_matrix: &[],
            mna_branches: &branches,
            mna_static_entries: &[],
            mna_inductance_entries: &mutual_entries,
            periodic_networks: &[],
            g_spectra: &spectra,
            c_spectra: &cap_spectra,
        };
        let dense = operator.to_dense();
        let dense_transpose = operator.to_dense_transpose();
        let x = (0..20)
            .map(|index| Complex64::new(index as Value * 0.13 - 0.4, 0.2 - index as Value * 0.07))
            .collect::<Vec<_>>();
        let forward = operator.apply(&x);
        let transpose = operator.apply_transpose(&x);
        for row in 0..20 {
            let expected_forward = (0..20).map(|col| dense[row][col] * x[col]).sum();
            let expected_transpose = (0..20).map(|col| dense[col][row] * x[col]).sum();
            assert_close(forward[row], expected_forward);
            assert_close(transpose[row], expected_transpose);
            for column in 0..20 {
                assert_eq!(dense_transpose[row][column], dense[column][row]);
            }
        }
    }

    #[test]
    fn periodic_mna_krylov_solve_includes_branch_unknowns_and_branch_rhs() {
        let mut config = HbConfig::new(1.0e6).with_harmonics(1);
        config.use_krylov = true;
        let mut solver = HbSolver::new(config, 1);
        solver.add_conductance(0, 0, 2.0);
        solver
            .try_add_periodic_voltage_source_branch(1, 0, 0, 1, "V1")
            .expect("the first canonical branch registers");
        let mut state = HbSolverState::new(1, 1);
        state.converged = true;
        let excitation = PeriodicAcExcitation {
            sideband: 0,
            injections: Vec::new(),
        };
        let branch_voltage = [(0, Complex64::new(1.0, 0.0))];
        let mut retained = None;
        solver
            .solve_periodic_ac_each_with_branch_voltages(
                &state,
                PeriodicSidebandWindow {
                    offset_hz: 1.0e4,
                    sideband_min: 0,
                    sideband_max: 0,
                },
                &[excitation],
                &[&branch_voltage],
                &NoAbort,
                |_, solution| {
                    retained = Some(solution);
                    Ok(())
                },
            )
            .expect("exact branch solve is certified");
        let solution = retained.expect("one PAC column is returned");
        assert_eq!(solution.len(), 2);
        assert_close(solution[0], Complex64::new(1.0, 0.0));
        assert_close(solution[1], Complex64::new(-2.0, 0.0));
    }

    #[test]
    fn zero_frequency_inductor_branch_preserves_positive_to_negative_current() {
        let mut config = HbConfig::new(1.0e6).with_harmonics(1);
        config.use_krylov = true;
        let mut solver = HbSolver::new(config, 1);
        solver
            .try_add_periodic_inductor_branch(1, 0, 1.0e-3, 1, "L1")
            .expect("the canonical inductor branch registers");
        let mut state = HbSolverState::new(1, 1);
        state.converged = true;
        let excitation = PeriodicAcExcitation {
            sideband: 0,
            injections: vec![(0, Complex64::new(2.0, 0.0))],
        };
        let mut retained = None;
        solver
            .solve_periodic_ac_each(
                &state,
                PeriodicSidebandWindow {
                    offset_hz: 0.0,
                    sideband_min: 0,
                    sideband_max: 0,
                },
                &[excitation],
                |_, solution| {
                    retained = Some(solution);
                    Ok(())
                },
            )
            .expect("the zero-frequency exact inductor system is certified");
        let solution = retained.expect("one PAC column is returned");
        assert_eq!(solution.len(), 2);
        assert_close(solution[0], Complex64::new(0.0, 0.0));
        assert_close(solution[1], Complex64::new(2.0, 0.0));
    }

    #[test]
    fn periodic_mna_registration_rejects_noncanonical_identity_order() {
        let mut solver = HbSolver::new(HbConfig::new(1.0e6).with_harmonics(1), 1);
        assert!(
            solver
                .try_add_periodic_voltage_source_branch(1, 0, 0, 2, "V1")
                .is_err(),
            "the first periodic branch cannot claim canonical ordinal two"
        );
        solver
            .try_add_periodic_voltage_source_branch(1, 0, 0, 1, "V1")
            .expect("the first canonical branch registers");
        assert!(
            solver
                .try_add_periodic_inductor_branch(1, 0, 1.0e-3, 2, "v1")
                .is_err(),
            "case-insensitive duplicate branch identities must fail closed"
        );
    }

    #[test]
    fn pnoise_adjoint_rejects_normwise_false_convergence_and_recovers_when_small() {
        // For nonsymmetric A = [[1, eps], [0, 1]], b = [1, 0], x = [1, 0]
        // is the exact NORMAL solution but a false TRANSPOSE solution.  Its
        // transpose residual has norm eps < GMRES_REL_TOL, while its second
        // equation has componentwise backward error eps/(eps*1) = 1.
        let eps = 1.0e-12;
        assert!(eps < super::super::krylov::GMRES_REL_TOL);
        let g = vec![(0, 0, 1.0), (0, 1, eps), (1, 1, 1.0)];
        let operator = PeriodicConversionOperator {
            num_nodes: 2,
            num_sidebands: 1,
            sideband_min: 0,
            offset_hz: 1.0,
            fundamental_hz: 1.0,
            g_matrix: &g,
            c_matrix: &[],
            l_matrix: &[],
            mna_branches: &[],
            mna_static_entries: &[],
            mna_inductance_entries: &[],
            periodic_networks: &[],
            g_spectra: &[],
            c_spectra: &[],
        };
        let solver = HbSolver::new(HbConfig::new(1.0).with_harmonics(1), 2);
        let rhs = vec![Complex64::new(1.0, 0.0), Complex64::new(0.0, 0.0)];
        let false_convergence = super::super::krylov::gmres(
            &|input| operator.apply_transpose(input),
            &IdentityPreconditioner,
            &rhs,
            2,
            1,
        );
        assert!(false_convergence.converged);
        assert!(false_convergence.relative_residual < super::super::krylov::GMRES_REL_TOL);
        assert_eq!(
            false_convergence.solution[1],
            Complex64::new(0.0, 0.0),
            "the normwise GMRES criterion did not resolve the low-scale equation"
        );

        let recovered = solver
            .qualify_periodic_noise_adjoint(&operator, &rhs, false_convergence, &mut None)
            .expect("a small uncertified Krylov solution is solved directly");
        assert_close(recovered[0], Complex64::new(1.0, 0.0));
        assert!(
            recovered[1].re < 0.0,
            "the transpose correction has the wrong sign"
        );
        assert_eq!(recovered[1].im, 0.0);
        let expected_correction = -eps;
        assert!(
            (recovered[1].re + eps).abs() <= 8.0 * Value::EPSILON * eps,
            "transpose correction {} differs from {} at its own scale",
            recovered[1].re,
            expected_correction
        );
    }

    #[test]
    fn pac_forward_rejects_normwise_false_convergence_and_recovers_when_small() {
        // For nonsymmetric A = [[1, 0], [eps, 1]], b = [1, 0], x = [1, 0]
        // has a normwise residual below GMRES_REL_TOL but leaves the second
        // equation wrong at its entire physical scale.
        let eps = 1.0e-12;
        assert!(eps < super::super::krylov::GMRES_REL_TOL);
        let g = vec![(0, 0, 1.0), (1, 0, eps), (1, 1, 1.0)];
        let operator = PeriodicConversionOperator {
            num_nodes: 2,
            num_sidebands: 1,
            sideband_min: 0,
            offset_hz: 1.0,
            fundamental_hz: 1.0,
            g_matrix: &g,
            c_matrix: &[],
            l_matrix: &[],
            mna_branches: &[],
            mna_static_entries: &[],
            mna_inductance_entries: &[],
            periodic_networks: &[],
            g_spectra: &[],
            c_spectra: &[],
        };
        let solver = HbSolver::new(HbConfig::new(1.0).with_harmonics(1), 2);
        let rhs = vec![Complex64::new(1.0, 0.0), Complex64::new(0.0, 0.0)];
        let false_convergence = super::super::krylov::gmres(
            &|input| operator.apply(input),
            &IdentityPreconditioner,
            &rhs,
            2,
            1,
        );
        assert!(false_convergence.converged);
        assert!(false_convergence.relative_residual < super::super::krylov::GMRES_REL_TOL);
        assert_eq!(
            false_convergence.solution[1],
            Complex64::new(0.0, 0.0),
            "the normwise GMRES criterion did not resolve the low-scale equation"
        );

        let recovered = solver
            .qualify_periodic_ac_solution(&operator, &rhs, false_convergence, &mut None)
            .expect("a small uncertified PAC solution is solved directly");
        assert_close(recovered[0], Complex64::new(1.0, 0.0));
        assert_eq!(recovered[1].im, 0.0);
        assert!(
            (recovered[1].re + eps).abs() <= 8.0 * Value::EPSILON * eps,
            "forward correction {} differs from {} at its own scale",
            recovered[1].re,
            -eps
        );
    }

    /// A candidate the certificate rejects at the Krylov threshold, where
    /// no dense matrix may be built, is recovered by the direct solver on
    /// the system assembled sparse from the operator's entries, which it
    /// keeps, factored, for the next right-hand side.
    #[test]
    fn pac_forward_recovers_an_uncertified_candidate_directly_at_krylov_threshold() {
        let dimension = super::super::krylov::KRYLOV_AUTO_THRESHOLD;
        let eps = 1.0e-12;
        let mut g = (0..dimension)
            .map(|index| (index, index, 1.0))
            .collect::<Vec<_>>();
        g.push((1, 0, eps));
        let operator = PeriodicConversionOperator {
            num_nodes: dimension,
            num_sidebands: 1,
            sideband_min: 0,
            offset_hz: 1.0,
            fundamental_hz: 1.0,
            g_matrix: &g,
            c_matrix: &[],
            l_matrix: &[],
            mna_branches: &[],
            mna_static_entries: &[],
            mna_inductance_entries: &[],
            periodic_networks: &[],
            g_spectra: &[],
            c_spectra: &[],
        };
        let solver = HbSolver::new(HbConfig::new(1.0).with_harmonics(1), dimension);
        let mut rhs = vec![Complex64::new(0.0, 0.0); dimension];
        rhs[0] = Complex64::new(1.0, 0.0);
        let mut false_solution = vec![Complex64::new(0.0, 0.0); dimension];
        false_solution[0] = Complex64::new(1.0, 0.0);
        let false_convergence = super::super::krylov::GmresOutcome {
            solution: false_solution,
            iterations: 1,
            relative_residual: eps,
            converged: true,
        };

        let mut direct = None;
        let recovered = solver
            .qualify_periodic_ac_solution(&operator, &rhs, false_convergence, &mut direct)
            .expect("a large uncertified PAC solution is solved directly");
        assert_close(recovered[0], Complex64::new(1.0, 0.0));
        assert!(
            (recovered[1].re + eps).abs() <= 8.0 * Value::EPSILON * eps,
            "forward correction {} differs from {} at its own scale",
            recovered[1].re,
            -eps
        );
        assert!(direct.is_some(), "the assembled system is kept");
    }

    /// A Krylov candidate that GMRES stopped on its normwise flag is still
    /// published when every equation holds at its own scale: the
    /// independent certificate decides, at any size.
    #[test]
    fn pac_forward_publishes_a_stalled_candidate_the_certificate_accepts() {
        let dimension = super::super::krylov::KRYLOV_AUTO_THRESHOLD;
        let g = (0..dimension)
            .map(|index| (index, index, 2.0))
            .collect::<Vec<_>>();
        let operator = PeriodicConversionOperator {
            num_nodes: dimension,
            num_sidebands: 1,
            sideband_min: 0,
            offset_hz: 1.0,
            fundamental_hz: 1.0,
            g_matrix: &g,
            c_matrix: &[],
            l_matrix: &[],
            mna_branches: &[],
            mna_static_entries: &[],
            mna_inductance_entries: &[],
            periodic_networks: &[],
            g_spectra: &[],
            c_spectra: &[],
        };
        let solver = HbSolver::new(HbConfig::new(1.0).with_harmonics(1), dimension);
        let rhs = vec![Complex64::new(1.0, 0.0); dimension];
        let stalled = super::super::krylov::GmresOutcome {
            solution: vec![Complex64::new(0.5, 0.0); dimension],
            iterations: 3,
            relative_residual: 1.2e-9,
            converged: false,
        };
        let solution = solver
            .qualify_periodic_ac_solution(&operator, &rhs, stalled, &mut None)
            .expect("a certified candidate is published whatever GMRES's normwise flag says");
        assert!(
            solution
                .iter()
                .all(|&value| value == Complex64::new(0.5, 0.0))
        );
    }

    /// GMRES leaves rounding remnants in a block no stimulus reaches (PSP's
    /// noise nodes in periodic AC), each the whole weight of its equation
    /// and far above the certificate's roundoff floor. The block's equations
    /// reference only one another, so the structure proves its zero and the
    /// refined candidate certifies;
    /// an unknown whose equation references a driven one is solved, not
    /// zeroed, and so is a driven unknown that references the block.
    #[test]
    fn a_krylov_candidate_takes_the_zero_of_a_block_no_stimulus_reaches() {
        // x0 = 1 (sideband 0); x1 = 0.5 x0 - 0.3 x2; {x2, x3} reference
        // only each other: 2 x2 + x3 = 0, x3 - 0.25 x2 = 0; x4 = x0.
        let g = [
            (0, 0, 1.0),
            (1, 1, 1.0),
            (1, 0, -0.5),
            (1, 2, 0.3),
            (2, 2, 2.0),
            (2, 3, 1.0),
            (3, 3, 1.0),
            (3, 2, -0.25),
            (4, 4, 1.0),
            (4, 0, -1.0),
        ];
        let operator = PeriodicConversionOperator {
            num_nodes: 5,
            num_sidebands: 2,
            sideband_min: 0,
            offset_hz: 1.0,
            fundamental_hz: 1.0,
            g_matrix: &g,
            c_matrix: &[],
            l_matrix: &[],
            mna_branches: &[],
            mna_static_entries: &[],
            mna_inductance_entries: &[],
            periodic_networks: &[],
            g_spectra: &[],
            c_spectra: &[],
        };
        let size = 10;
        let mut rhs = vec![Complex64::ZERO; size];
        rhs[0] = Complex64::new(1.0, 0.0);
        let mut solution = vec![Complex64::ZERO; size];
        solution[0] = Complex64::new(1.0, 0.0);
        solution[2] = Complex64::new(0.5, 0.0);
        solution[8] = Complex64::new(1.0, 0.0);
        let mut remnant = solution.clone();
        remnant[4] = Complex64::new(1.0e-17, 0.0);
        remnant[7] = Complex64::new(0.0, -3.0e-18);
        let visit = |visitor: &mut dyn FnMut(usize, usize, Complex64)| {
            operator.visit_entries(|row, column, value| visitor(column, row, value));
        };
        assert!(matches!(
            rspice_matrix::certify_complex_transpose_solution_by_entry_visitor(
                size, size, &remnant, &rhs, visit
            ),
            Err(rspice_matrix::SolverError::InaccurateSolution(_))
        ));
        let reach = SidebandReach::new(size, 2, false, |visitor| operator.visit_entries(visitor));
        let refined = refine_krylov_candidate(
            &|input| operator.apply(input),
            &visit,
            &IdentityPreconditioner,
            &rhs,
            Some(&reach),
            super::super::krylov::GmresOutcome {
                solution: remnant,
                iterations: 4,
                relative_residual: 1.0e-17,
                converged: true,
            },
            4,
            &NoAbort,
        )
        .expect("the remnants are zeroed and the candidate refined");
        assert_eq!(refined.solution, solution);
        let solver = HbSolver::new(HbConfig::new(1.0).with_harmonics(1), 5);
        solver
            .qualify_periodic_ac_solution(&operator, &rhs, refined, &mut None)
            .expect("the projected candidate certifies");
    }

    #[test]
    fn conversion_operator_preserves_sub_1e_30_inductor_admittance() {
        let inductance = libm::scalbn(1.0, -100);
        assert!(inductance < 1.0e-30 && inductance > 0.0);
        let offset_hz = 1.0e9;
        let l = [(0, 0, inductance)];
        let operator = PeriodicConversionOperator {
            num_nodes: 1,
            num_sidebands: 1,
            sideband_min: 0,
            offset_hz,
            fundamental_hz: 1.0e6,
            g_matrix: &[],
            c_matrix: &[],
            l_matrix: &l,
            mna_branches: &[],
            mna_static_entries: &[],
            mna_inductance_entries: &[],
            periodic_networks: &[],
            g_spectra: &[],
            c_spectra: &[],
        };
        operator.validate("sub-cutoff inductor test").unwrap();
        let expected = Complex64::new(0.0, -1.0 / (2.0 * PI * offset_hz * inductance));
        assert_close(operator.apply(&[Complex64::new(1.0, 0.0)])[0], expected);
        let block = operator.try_harmonic_block(0, false).unwrap();
        assert_close(block[0], expected);
    }

    #[test]
    fn conversion_operator_rejects_capacitance_admittance_underflow() {
        let min_subnormal = Value::from_bits(1);
        let offset_hz = 0.125 / (2.0 * PI);
        let static_c = [(0, 0, min_subnormal)];
        let static_operator = PeriodicConversionOperator {
            num_nodes: 1,
            num_sidebands: 2,
            sideband_min: 0,
            offset_hz,
            fundamental_hz: 1.0 / (2.0 * PI),
            g_matrix: &[],
            c_matrix: &static_c,
            l_matrix: &[],
            mna_branches: &[],
            mna_static_entries: &[],
            mna_inductance_entries: &[],
            periodic_networks: &[],
            g_spectra: &[],
            c_spectra: &[],
        };
        let static_error = static_operator
            .validate("static capacitance underflow test")
            .expect_err("a nonzero static capacitance may not round to zero admittance");
        assert!(
            static_error
                .to_string()
                .contains("non-representable admittance"),
            "{static_error}"
        );

        let periodic_c = [(0, 0, vec![Complex64::new(min_subnormal, 0.0)])];
        let periodic_operator = PeriodicConversionOperator {
            num_nodes: 1,
            num_sidebands: 2,
            sideband_min: 0,
            offset_hz,
            fundamental_hz: 1.0 / (2.0 * PI),
            g_matrix: &[],
            c_matrix: &[],
            l_matrix: &[],
            mna_branches: &[],
            mna_static_entries: &[],
            mna_inductance_entries: &[],
            periodic_networks: &[],
            g_spectra: &[],
            c_spectra: &periodic_c,
        };
        let periodic_error = periodic_operator
            .validate("periodic capacitance underflow test")
            .expect_err("a nonzero periodic capacitance may not round to zero admittance");
        assert!(
            periodic_error
                .to_string()
                .contains("non-representable admittance"),
            "{periodic_error}"
        );
    }

    /// Erasing or overflowing a sampled value is a failure of the state the
    /// samples came from, which a Newton trial rejects and continuation steps
    /// around; a waveform that does not fill the grid is the system's.
    #[test]
    fn periodic_spectrum_scales_extreme_waveforms_and_rejects_erasure() {
        let config = HbConfig::new(1.0e6).with_harmonics(1);
        let mut solver = HbSolver::new(config, 1);
        let sample_count = solver.fft.size();

        let maximum = vec![Value::MAX; sample_count];
        let maximum_spectrum = solver
            .checked_periodic_spectrum(&maximum, 1, "maximum waveform")
            .expect("a representable maximum DC coefficient survives the scaled FFT");
        assert_eq!(maximum_spectrum[0], Complex64::new(Value::MAX, 0.0));

        let mut erased = vec![0.0; sample_count];
        erased[0] = Value::from_bits(1);
        let error = solver
            .checked_periodic_spectrum(&erased, 1, "minimum impulse")
            .expect_err("an unrepresentable nonzero Fourier coefficient must not become zero");
        assert!(matches!(error, HbError::NonFiniteSample(_)), "{error}");
        assert!(
            error
                .to_string()
                .contains("not representable at its physical scale"),
            "{error}"
        );

        let mut mixed_scale = vec![0.0; sample_count];
        mixed_scale[0] = Value::MAX;
        mixed_scale[1] = -Value::MAX;
        mixed_scale[2] = sample_count as Value * Value::from_bits(1);
        let error = solver
            .checked_periodic_spectrum(&mixed_scale, 1, "mixed-scale cancellation waveform")
            .expect_err("normalization may not erase a representable DC residue");
        assert!(matches!(error, HbError::NonFiniteSample(_)), "{error}");
        assert!(
            error
                .to_string()
                .contains("not representable at the shared Fourier scale"),
            "{error}"
        );

        mixed_scale[2] = Value::INFINITY;
        let error = solver
            .checked_periodic_spectrum(&mixed_scale, 1, "overflowed waveform")
            .unwrap_err();
        assert!(matches!(error, HbError::NonFiniteSample(_)), "{error}");
        let error = solver
            .checked_periodic_spectrum(&mixed_scale[1..], 1, "short waveform")
            .unwrap_err();
        assert!(matches!(error, HbError::InvalidCircuit(_)), "{error}");
    }

    #[test]
    fn periodic_spectra_preserve_sub_1e_30_device_derivatives() {
        let config = HbConfig::new(1.0e6).with_harmonics(1);
        let mut solver = HbSolver::new(config, 4);
        let device = NonlinearDeviceInstance::nmos(0, 1, 2, 3, 0.0, 5.0e-31, 0.0)
            .with_intrinsic_gate(5.0e-31);
        solver.add_nonlinear_device(device);
        let mut state = HbSolverState::new(4, 1);
        state.x[0][0] = Complex64::new(0.5, 0.0);
        state.x[1][0] = Complex64::new(1.0, 0.0);

        let conductance = solver.conductance_spectra(&state, 1, true).unwrap();
        let gm = conductance
            .iter()
            .find(|(row, column, _)| *row == 0 && *column == 1)
            .map(|(_, _, spectrum)| spectrum[0].re)
            .expect("the sub-1e-30 MOS transconductance remains in the spectrum");
        assert!(gm != 0.0 && gm.abs() < 1.0e-30, "gm={gm}");

        let capacitance = solver.capacitance_spectra(&state, 1, true).unwrap();
        assert!(
            capacitance.iter().any(|(_, _, spectrum)| {
                let dc = spectrum[0];
                dc != Complex64::new(0.0, 0.0) && dc.norm() < 1.0e-30
            }),
            "the sub-1e-30 MOS charge derivative was discarded: {capacitance:?}"
        );
    }

    #[test]
    fn periodic_operator_and_state_validation_fail_closed() {
        let invalid_spectra = [(1, 0, vec![Complex64::new(1.0, 0.0)])];
        let operator = PeriodicConversionOperator {
            num_nodes: 1,
            num_sidebands: 1,
            sideband_min: 0,
            offset_hz: 1.0,
            fundamental_hz: 1.0,
            g_matrix: &[],
            c_matrix: &[],
            l_matrix: &[],
            mna_branches: &[],
            mna_static_entries: &[],
            mna_inductance_entries: &[],
            periodic_networks: &[],
            g_spectra: &invalid_spectra,
            c_spectra: &[],
        };
        let error = operator
            .validate("invalid periodic spectrum test")
            .expect_err("out-of-range periodic stamps must fail before solving");
        assert!(
            error
                .to_string()
                .contains("outside its 1-unknown MNA operator"),
            "{error}"
        );

        let config = HbConfig::new(1.0e6).with_harmonics(1);
        let mut solver = HbSolver::new(config, 2);
        solver.add_nonlinear_device(NonlinearDeviceInstance::diode(0, 1, 1.0e-14, 1.0));
        let mut state = HbSolverState::new(2, 1);
        state.x[0][0] = Complex64::new(Value::NAN, 0.0);
        let error = solver
            .conductance_spectra(&state, 1, true)
            .expect_err("non-finite periodic state must fail before device evaluation");
        assert!(
            error
                .to_string()
                .contains("node 0 harmonic 0 is non-finite")
        );
    }

    #[test]
    fn periodic_ac_rejects_invalid_or_cancelled_excitations() {
        let config = HbConfig::new(1.0e6).with_harmonics(1);
        let mut solver = HbSolver::new(config, 1);
        solver.add_conductance(0, 0, 1.0);
        let state = HbSolverState::new(1, 1);

        for (excitation, expected) in [
            (
                PeriodicAcExcitation {
                    sideband: 0,
                    injections: vec![(1, Complex64::new(1.0, 0.0))],
                },
                "outside the 1-node solver",
            ),
            (
                PeriodicAcExcitation {
                    sideband: 0,
                    injections: vec![(0, Complex64::new(Value::NAN, 0.0))],
                },
                "non-finite injection",
            ),
            (
                PeriodicAcExcitation {
                    sideband: 0,
                    injections: vec![
                        (0, Complex64::new(1.0, 0.0)),
                        (0, Complex64::new(-1.0, 0.0)),
                    ],
                },
                "no nonzero in-range injection",
            ),
        ] {
            let error = solver
                .solve_periodic_ac(
                    &state,
                    PeriodicSidebandWindow {
                        offset_hz: 1.0e3,
                        sideband_min: 0,
                        sideband_max: 0,
                    },
                    &[excitation],
                )
                .expect_err("invalid PAC excitation evidence must fail closed");
            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    #[test]
    fn periodic_operators_reject_invalid_direct_solver_devices_before_sampling() {
        let config = HbConfig::new(1.0e6).with_harmonics(1);
        let mut solver = HbSolver::new(config, 1);
        let mut diode = NonlinearDeviceInstance::diode(0, 0, 1.0e-14, 1.0);
        diode.params.cap_a = DepletionCap::new(1.0e-12, 0.7, 1.01, 0.5);
        solver.add_nonlinear_device(diode);
        let state = HbSolverState::new(1, 1);

        for error in [
            solver
                .conductance_spectra(&state, 1, true)
                .expect_err("PAC conductance sampling must validate direct solver devices"),
            solver
                .capacitance_spectra(&state, 1, true)
                .expect_err("PAC/PNoise charge sampling must validate direct solver devices"),
        ] {
            assert!(
                error.to_string().contains("grading coefficient"),
                "wrong periodic-device validation diagnostic: {error}"
            );
        }
    }

    #[test]
    fn periodic_ac_propagates_a_stream_consumer_abort_between_columns() {
        let config = HbConfig::new(1.0e6).with_harmonics(1);
        let mut solver = HbSolver::new(config, 1);
        solver.add_conductance(0, 0, 1.0);
        let state = HbSolverState::new(1, 1);
        let excitations = [
            PeriodicAcExcitation {
                sideband: 0,
                injections: vec![(0, Complex64::new(1.0, 0.0))],
            },
            PeriodicAcExcitation {
                sideband: 0,
                injections: vec![(0, Complex64::new(2.0, 0.0))],
            },
        ];
        let mut consumed = 0;
        let error = solver
            .solve_periodic_ac_each(
                &state,
                PeriodicSidebandWindow {
                    offset_hz: 1.0e3,
                    sideband_min: 0,
                    sideband_max: 0,
                },
                &excitations,
                |_, _| {
                    consumed += 1;
                    Err(HbError::Aborted)
                },
            )
            .expect_err("the consumer abort must stop the column stream");
        assert!(matches!(error, HbError::Aborted));
        assert_eq!(consumed, 1, "no later excitation may be solved or consumed");
    }

    #[test]
    fn periodic_allocation_failure_is_returned_as_a_solver_error() {
        let error = try_zeroed_complex_values(usize::MAX, "PAC allocation regression")
            .expect_err("an impossible capacity must fail without panicking");
        assert!(error.to_string().contains("allocation failed"), "{error}");
    }

    /// The adjoint's twin of
    /// `pac_forward_recovers_an_uncertified_candidate_directly_at_krylov_threshold`.
    #[test]
    fn pnoise_adjoint_recovers_an_uncertified_candidate_directly_at_krylov_threshold() {
        let dimension = super::super::krylov::KRYLOV_AUTO_THRESHOLD;
        let eps = 1.0e-12;
        let mut g = (0..dimension)
            .map(|index| (index, index, 1.0))
            .collect::<Vec<_>>();
        g.push((0, 1, eps));
        let operator = PeriodicConversionOperator {
            num_nodes: dimension,
            num_sidebands: 1,
            sideband_min: 0,
            offset_hz: 1.0,
            fundamental_hz: 1.0,
            g_matrix: &g,
            c_matrix: &[],
            l_matrix: &[],
            mna_branches: &[],
            mna_static_entries: &[],
            mna_inductance_entries: &[],
            periodic_networks: &[],
            g_spectra: &[],
            c_spectra: &[],
        };
        let solver = HbSolver::new(HbConfig::new(1.0).with_harmonics(1), dimension);
        let mut rhs = vec![Complex64::new(0.0, 0.0); dimension];
        rhs[0] = Complex64::new(1.0, 0.0);
        let mut false_solution = vec![Complex64::new(0.0, 0.0); dimension];
        false_solution[0] = Complex64::new(1.0, 0.0);
        let false_convergence = super::super::krylov::GmresOutcome {
            solution: false_solution,
            iterations: 1,
            relative_residual: eps,
            converged: true,
        };

        let mut direct = None;
        let recovered = solver
            .qualify_periodic_noise_adjoint(&operator, &rhs, false_convergence, &mut direct)
            .expect("a large uncertified adjoint is solved directly");
        assert_close(recovered[0], Complex64::new(1.0, 0.0));
        assert!(
            (recovered[1].re + eps).abs() <= 8.0 * Value::EPSILON * eps,
            "adjoint correction {} differs from {} at its own scale",
            recovered[1].re,
            -eps
        );
        assert!(direct.is_some(), "the assembled system is kept");
    }

    #[test]
    fn periodic_preconditioner_factors_sideband_blocks_sparse_at_dense_entry_boundary() {
        let dimension = super::super::krylov::KRYLOV_AUTO_THRESHOLD;
        let g = (0..dimension)
            .map(|index| (index, index, 2.0))
            .collect::<Vec<_>>();
        let operator = PeriodicConversionOperator {
            num_nodes: dimension,
            num_sidebands: 1,
            sideband_min: 0,
            offset_hz: 1.0,
            fundamental_hz: 1.0,
            g_matrix: &g,
            c_matrix: &[],
            l_matrix: &[],
            mna_branches: &[],
            mna_static_entries: &[],
            mna_inductance_entries: &[],
            periodic_networks: &[],
            g_spectra: &[],
            c_spectra: &[],
        };

        let preconditioner = PeriodicPreconditioner::build(&operator, true)
            .expect("threshold-size production preconditioner builds");
        let PeriodicPreconditioner::SparseBlock(sparse) = &preconditioner else {
            panic!("dense block entries equal to the strict limit must be factored sparse");
        };
        let (lower, upper) = sparse.blocks[0].borrow().factors.factor_nnz();
        assert!(
            lower + upper <= 8 * dimension,
            "a diagonal block's factors stay linear in the system: {lower} + {upper} entries"
        );
        let residual = vec![Complex64::new(4.0, -2.0); dimension];
        let scaled = super::super::krylov::KrylovPreconditioner::apply(&preconditioner, &residual);
        for value in scaled {
            assert_close(value, Complex64::new(2.0, -1.0));
        }
    }

    #[test]
    fn sparse_sideband_blocks_precondition_as_the_dense_blocks_do() {
        let g = vec![
            (0, 0, 3.0e-3),
            (0, 1, -1.0e-3),
            (1, 0, -2.0e-3),
            (1, 1, 4.0e-3),
            (2, 2, 1.0e-3),
        ];
        let c = vec![(0, 0, 2.0e-12), (1, 1, 3.0e-12), (2, 2, 1.0e-12)];
        let spectra = vec![
            (
                1,
                2,
                vec![
                    Complex64::new(5.0e-3, 0.0),
                    Complex64::new(1.0e-3, -2.0e-3),
                    Complex64::new(4.0e-4, 1.0e-4),
                ],
            ),
            (
                2,
                1,
                vec![Complex64::new(-1.0e-3, 0.0), Complex64::new(2.0e-4, 0.0)],
            ),
        ];
        let branches = [
            ExactMnaBranch::VoltageSource {
                branch_ordinal: 1,
                node_pos: 1,
                node_neg: 0,
                source_index: 0,
                source: None,
            },
            ExactMnaBranch::Inductor {
                branch_ordinal: 2,
                node_pos: 2,
                node_neg: 3,
                inductance: 1.0e-6,
            },
        ];
        let operator = PeriodicConversionOperator {
            num_nodes: 3,
            num_sidebands: 5,
            sideband_min: -2,
            offset_hz: 3.0e5,
            fundamental_hz: 1.0e6,
            g_matrix: &g,
            c_matrix: &c,
            l_matrix: &[],
            mna_branches: &branches,
            mna_static_entries: &[],
            mna_inductance_entries: &[],
            periodic_networks: &[],
            g_spectra: &spectra,
            c_spectra: &[],
        };
        operator
            .validate("sparse block test")
            .expect("the test operator is well formed");
        let residual = (0..25)
            .map(|index| Complex64::new(1.0 + 0.1 * index as Value, 0.5 - 0.03 * index as Value))
            .collect::<Vec<_>>();
        for transpose in [false, true] {
            let dense = PeriodicBlockPreconditioner::try_build(&operator, transpose)
                .expect("dense sideband blocks factor");
            let sparse = PeriodicSparseBlockPreconditioner::try_build(&operator, transpose)
                .expect("sparse sideband blocks factor");
            let expected = super::super::krylov::KrylovPreconditioner::apply(&dense, &residual);
            let actual = super::super::krylov::KrylovPreconditioner::apply(&sparse, &residual);
            let scale = expected
                .iter()
                .map(|value| value.norm())
                .fold(0.0, Value::max);
            for (actual, expected) in actual.into_iter().zip(expected) {
                assert!(
                    (actual - expected).norm() <= 1.0e-10 * scale,
                    "transpose={transpose}: sparse {actual} against dense {expected}"
                );
            }
        }
    }

    /// GMRES on the time-averaged sideband blocks of a hard-switching mixer
    /// past the dense block limit: nine cells, each an ideal grounded source
    /// behind 100 ohms driving a 1 mS, 1 pF load through a switch that
    /// conducts 5 mS for half the period and nothing for the other half,
    /// alternate cells in antiphase and the outputs chained by 0.1 mS; 36
    /// MNA unknowns on 51 sidebands, every switch harmonic kept.
    #[test]
    fn a_hard_switching_mixer_past_the_dense_block_limit_converges_on_its_sideband_blocks() {
        const CELLS: usize = 9;
        const HALF_WINDOW: i32 = 25;
        let sidebands = 2 * HALF_WINDOW as usize + 1;
        let (g_switch, g_source, g_load, g_chain, c_load) =
            (5.0e-3, 1.0e-2, 1.0e-3, 1.0e-4, 1.0e-12);
        let nodes = 3 * CELLS;
        let mut g = Vec::new();
        let mut c = Vec::new();
        let mut spectra = Vec::new();
        let mut branches = Vec::new();
        let conductance = |g: &mut Vec<(usize, usize, Value)>, a: usize, b: usize, value: Value| {
            g.extend([(a, a, value), (b, b, value), (a, b, -value), (b, a, -value)]);
        };
        for cell in 0..CELLS {
            let (source, input, output) = (3 * cell, 3 * cell + 1, 3 * cell + 2);
            conductance(&mut g, source, input, g_source);
            g.push((output, output, g_load));
            c.push((output, output, c_load));
            if cell + 1 < CELLS {
                conductance(&mut g, output, 3 * (cell + 1) + 2, g_chain);
            }
            branches.push(ExactMnaBranch::VoltageSource {
                branch_ordinal: cell + 1,
                node_pos: source + 1,
                node_neg: 0,
                source_index: cell,
                source: None,
            });
            // A 50% square wave's Fourier series; antiphase flips odd terms.
            let antiphase = if cell % 2 == 1 { -1.0 } else { 1.0 };
            let square = (0..sidebands)
                .map(|harmonic| {
                    let value = if harmonic == 0 {
                        0.5 * g_switch
                    } else {
                        match harmonic % 4 {
                            1 => g_switch / (PI * harmonic as Value),
                            3 => -g_switch / (PI * harmonic as Value),
                            _ => 0.0,
                        }
                    };
                    let sign = if harmonic % 2 == 1 { antiphase } else { 1.0 };
                    Complex64::new(sign * value, 0.0)
                })
                .collect::<Vec<_>>();
            let negated = square.iter().map(|value| -value).collect::<Vec<_>>();
            spectra.push((input, input, square.clone()));
            spectra.push((output, output, square));
            spectra.push((input, output, negated.clone()));
            spectra.push((output, input, negated));
        }
        let operator = PeriodicConversionOperator {
            num_nodes: nodes,
            num_sidebands: sidebands,
            sideband_min: -HALF_WINDOW,
            offset_hz: 1.0e5,
            fundamental_hz: 1.0e7,
            g_matrix: &g,
            c_matrix: &c,
            l_matrix: &[],
            mna_branches: &branches,
            mna_static_entries: &[],
            mna_inductance_entries: &[],
            periodic_networks: &[],
            g_spectra: &spectra,
            c_spectra: &[],
        };
        operator
            .validate("switching mixer test")
            .expect("the mixer operator is well formed");
        let size = (nodes + CELLS) * sidebands;
        let mut rhs = vec![Complex64::ZERO; size];
        rhs[sidebands + HALF_WINDOW as usize] = Complex64::new(1.0e-3, 0.0);

        let preconditioner = PeriodicPreconditioner::build(&operator, false)
            .expect("the mixer's sideband blocks factor");
        assert!(
            matches!(&preconditioner, PeriodicPreconditioner::SparseBlock(_)),
            "36 unknowns on 51 sidebands are past the dense block limit"
        );
        let outcome = super::super::krylov::gmres(
            &|input| operator.apply(input),
            &preconditioner,
            &rhs,
            30,
            6,
        );
        assert!(
            outcome.converged && outcome.iterations <= 40,
            "GMRES on the sideband blocks took {} iterations to a relative residual of {:.3e}",
            outcome.iterations,
            outcome.relative_residual
        );
        let outcome = refine_krylov_candidate(
            &|input| operator.apply(input),
            &|visitor| operator.visit_entries(|row, column, value| visitor(column, row, value)),
            &preconditioner,
            &rhs,
            None,
            outcome,
            30,
            &crate::abort_signal::NoAbort,
        )
        .expect("the candidate refines");
        assert!(outcome.converged, "the candidate is certified");

        let mut direct = HbSolver::assemble_complex_entry_system(size, false, |visitor| {
            operator.visit_entries(visitor)
        })
        .expect("the mixer assembles sparse");
        let expected = HbSolver::solve_complex_entry_system(&mut direct, &rhs)
            .expect("the mixer solves directly");
        let scale = expected
            .iter()
            .map(|value| value.norm())
            .fold(0.0, Value::max);
        for (actual, expected) in outcome.solution.iter().zip(&expected) {
            assert!(
                (actual - expected).norm() <= 1.0e-9 * scale,
                "GMRES {actual} against the direct solve's {expected}"
            );
        }
    }

    #[test]
    fn periodic_diagonal_preconditioner_rejects_nonfinite_accumulation() {
        let dimension = super::super::krylov::KRYLOV_AUTO_THRESHOLD;
        let mut g = (0..dimension)
            .map(|index| (index, index, 2.0))
            .collect::<Vec<_>>();
        g.push((0, 0, Value::MAX));
        g.push((0, 0, Value::MAX));
        let operator = PeriodicConversionOperator {
            num_nodes: dimension,
            num_sidebands: 1,
            sideband_min: 0,
            offset_hz: 1.0,
            fundamental_hz: 1.0,
            g_matrix: &g,
            c_matrix: &[],
            l_matrix: &[],
            mna_branches: &[],
            mna_static_entries: &[],
            mna_inductance_entries: &[],
            periodic_networks: &[],
            g_spectra: &[],
            c_spectra: &[],
        };

        let error = match PeriodicPreconditioner::build(&operator, true) {
            Err(error) => error,
            Ok(_) => panic!("overflowed diagonal accumulation must fail before iteration"),
        };
        let HbError::InvalidCircuit(message) = error else {
            panic!("unexpected error: {error}");
        };
        assert!(message.contains("entry 0"), "{message}");
        assert!(
            message.contains("non-finite after stamp accumulation"),
            "{message}"
        );
    }

    #[test]
    fn pnoise_adjoint_never_dense_fallbacks_after_structural_certificate_failure() {
        let invalid_spectra = vec![(1, 0, vec![Complex64::new(1.0, 0.0)])];
        let operator = PeriodicConversionOperator {
            num_nodes: 1,
            num_sidebands: 1,
            sideband_min: 0,
            offset_hz: 1.0,
            fundamental_hz: 1.0,
            g_matrix: &[],
            c_matrix: &[],
            l_matrix: &[],
            mna_branches: &[],
            mna_static_entries: &[],
            mna_inductance_entries: &[],
            periodic_networks: &[],
            g_spectra: &invalid_spectra,
            c_spectra: &[],
        };
        let solver = HbSolver::new(HbConfig::new(1.0).with_harmonics(1), 1);
        let outcome = super::super::krylov::GmresOutcome {
            solution: vec![Complex64::new(1.0, 0.0)],
            iterations: 1,
            relative_residual: 0.0,
            converged: true,
        };

        let error = solver
            .qualify_periodic_noise_adjoint(
                &operator,
                &[Complex64::new(1.0, 0.0)],
                outcome,
                &mut None,
            )
            .expect_err("structural certificate failures must bypass direct recovery");
        let HbError::InvalidCircuit(message) = error else {
            panic!("unexpected error: {error}");
        };
        assert!(
            message.contains("outside native 1x1 matrix"),
            "message={message}"
        );
    }

    #[test]
    fn the_conversion_reach_is_the_last_harmonic_above_tolerance_in_its_own_equation() {
        let c = |re: f64| Complex64::new(re, 0.0);
        // Row 0: a pumped conductance decaying tenfold per harmonic, beside a
        // roundoff-level coupling that never decays. Row 2: a constraint
        // row's unit stamp, in other units and not pumped.
        let spectra = vec![
            (0, 0, vec![c(2e-4), c(2e-5), c(2e-6), c(2e-7), c(2e-8)]),
            (0, 1, vec![c(1e-12); 5]),
            (2, 2, vec![c(1.0)]),
        ];
        assert_eq!(spectral_reach(&spectra, &[], 1e-3), 2);
        assert_eq!(spectral_reach(&spectra, &[], 1e-5), 4);
        // A row's static stamps count toward its scale.
        let weak = vec![(1, 1, vec![c(1e-6); 4])];
        assert_eq!(spectral_reach(&weak, &[], 1e-3), 3);
        assert_eq!(spectral_reach(&weak, &[(1, 0, 1.0)], 1e-3), 0);
        // An imaginary coefficient counts by its magnitude.
        let quadrature = vec![(0, 0, vec![c(1.0), Complex64::new(0.0, 0.01)])];
        assert_eq!(spectral_reach(&quadrature, &[], 1e-3), 1);
        assert_eq!(spectral_reach(&[], &[], 1e-3), 0);
        assert_eq!(spectral_reach(&[(0, 0, vec![c(0.0)])], &[], 1e-3), 0);
    }

    #[test]
    fn conversion_operator_contains_only_physical_conductance() {
        let g = vec![(0, 0, 1.0e-18), (1, 1, 2.0e-18)];
        let operator = test_operator(&g, &[], &[], &[]);
        let dense = operator.to_dense();

        for sideband in 0..operator.num_sidebands {
            assert_eq!(dense[sideband][sideband], Complex64::new(1.0e-18, 0.0));
            let node_1 = operator.num_sidebands + sideband;
            assert_eq!(dense[node_1][node_1], Complex64::new(2.0e-18, 0.0));
        }
    }

    #[test]
    fn matrix_free_conversion_solve_matches_direct_lu() {
        let g = vec![(0, 0, 10.0), (0, 1, -1.0), (1, 0, -0.5), (1, 1, 8.0)];
        let c = vec![(0, 0, 2e-12), (1, 1, 3e-12)];
        let spectra = vec![(
            0,
            0,
            vec![
                Complex64::new(0.7, 0.0),
                Complex64::new(0.01, -0.005),
                Complex64::new(0.003, 0.001),
                Complex64::new(0.001, 0.0),
                Complex64::new(0.0002, 0.0),
            ],
        )];
        let operator = test_operator(&g, &c, &spectra, &[]);
        let rhs = (0..10)
            .map(|index| Complex64::new(0.1 + index as Value * 0.03, -0.02 * index as Value))
            .collect::<Vec<_>>();
        let preconditioner = PeriodicPreconditioner::build(&operator, false)
            .expect("small matrix-free conversion preconditioner builds");
        assert!(matches!(&preconditioner, PeriodicPreconditioner::Block(_)));
        let outcome = super::super::krylov::gmres(
            &|input| operator.apply(input),
            &preconditioner,
            &rhs,
            10,
            6,
        );
        assert!(outcome.converged, "relative={}", outcome.relative_residual);

        let dense = operator.to_dense();
        let mut flat = Vec::with_capacity(100);
        for row in &dense {
            flat.extend_from_slice(row);
        }
        let factors = super::super::krylov::LuFactors::factor(flat, 10);
        let mut direct = rhs.clone();
        factors.solve_in_place(&mut direct);
        for (actual, expected) in outcome.solution.into_iter().zip(direct) {
            assert_close(actual, expected);
        }
    }
}
