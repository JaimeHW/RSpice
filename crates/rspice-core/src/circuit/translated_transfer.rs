//! The rational transfers of translated `s_xfer` code models, kept so a
//! small-signal analysis can name the instance whose transfer has no finite
//! answer at its frequency.
//!
//! A translated transfer is a chain of integrator states. Where its frequency
//! lands on a pole, those states have no finite answer and the circuit's
//! matrix is singular; far above its poles, its lowest state falls below the
//! smallest double. Either way the solve can only report the matrix, so the
//! analysis names the A-card instead. A small-signal analysis checks each
//! frequency first, as the code model's own stamp of its transfer has no
//! finite value there. Harmonic balance and periodic AC solve the native
//! network, which a feedback loop around the transfer can keep regular, so
//! they look for the transfer only once their solve finds its matrix
//! singular.

use super::*;
use crate::{Complex64, SimulationError};

/// One translated transfer's realized denominator.
#[derive(Clone, Debug)]
pub(crate) struct TranslatedTransfer {
    /// The A-card the transfer belongs to.
    pub(crate) owner: String,
    /// The denominator over the realized states in σ = s/Ω, ascending and
    /// monic, its integrators' constant terms included.
    pub(crate) denominator: Vec<f64>,
    /// Ω, in rad/s: the frequency the realization is balanced at.
    pub(crate) frequency_scale: f64,
    /// The gain that feeds the top state.
    pub(crate) input_gain: f64,
}

impl TranslatedTransfer {
    /// Why the transfer has no finite `answer` (as "small-signal") at
    /// angular frequency `omega`, of either sign, or `None` when it has one.
    fn refusal_at(&self, omega: Value, answer: &str) -> Option<String> {
        // The coefficients are real, so D(−jx) is the conjugate of D(jx).
        let omega = omega.abs();
        let x = omega / self.frequency_scale;
        let order = self.denominator.len() - 1;
        // Horner's rule in complex arithmetic, with its rounding bound: the
        // computed D(jx) is within γ·Σ|d_k|·x^k of the true one, γ = mε/(1 − mε)
        // for the m = 4n + 2 real operations of a complex step.
        let mut value = Complex64::new(0.0, 0.0);
        let mut magnitude = 0.0;
        for &coefficient in self.denominator.iter().rev() {
            value = value * Complex64::new(0.0, x) + coefficient;
            magnitude = magnitude * x + coefficient.abs();
        }
        let frequency_hz = omega / (2.0 * std::f64::consts::PI);
        let at = if frequency_hz == 0.0 {
            "at DC".to_string()
        } else {
            format!("at {frequency_hz:.6e} Hz")
        };
        if magnitude.is_finite() {
            let operations = (4 * order + 2) as f64 * f64::EPSILON / 2.0;
            let bound = operations / (1.0 - operations) * magnitude;
            if value.norm() <= bound {
                return Some(format!(
                    "{} has no finite {answer} answer {at}: its s_xfer transfer has a pole \
                     there",
                    self.owner
                ));
            }
        }
        // Far above every pole, |D(jx)| ≥ x^n − Σ_{k<n} |d_k| x^k ≥ x^n / 2, and
        // the lowest state is the top state's input over D(jx). When that is
        // below the smallest normal double for a unit input, no solve holds it.
        let lower: f64 = self.denominator[..order]
            .iter()
            .map(|value| value.abs())
            .sum();
        if x >= 2.0 * lower.max(1.0) {
            let lowest = self.input_gain.abs().log2() + 1.0 - order as f64 * x.log2();
            if lowest < f64::MIN_POSITIVE.log2() {
                return Some(format!(
                    "{}'s s_xfer internal state is too small to represent {at}, so it has no \
                     {answer} answer there",
                    self.owner
                ));
            }
        }
        None
    }
}

impl CircuitData {
    /// Refuse a small-signal solve at angular frequency `omega` that lands on
    /// a translated transfer's pole, or that its states cannot represent,
    /// naming the instance.
    pub(crate) fn refuse_translated_transfers_at(
        &self,
        omega: Value,
    ) -> Result<(), SimulationError> {
        match self
            .translated_transfers
            .iter()
            .find_map(|transfer| transfer.refusal_at(omega, "small-signal"))
        {
            Some(reason) => Err(SimulationError::Circuit(reason)),
            None => Ok(()),
        }
    }

    /// The translated transfer that accounts for a singular solve at any of
    /// `frequencies` in hertz, named, for an analysis whose answer is
    /// `answer` (as "harmonic-balance"); `None` when no transfer does.
    pub(crate) fn translated_transfer_on(
        &self,
        frequencies: impl IntoIterator<Item = Value>,
        answer: &str,
    ) -> Option<String> {
        if self.translated_transfers.is_empty() {
            return None;
        }
        frequencies.into_iter().find_map(|frequency| {
            let omega = 2.0 * std::f64::consts::PI * frequency;
            self.translated_transfers
                .iter()
                .find_map(|transfer| transfer.refusal_at(omega, answer))
        })
    }
}
