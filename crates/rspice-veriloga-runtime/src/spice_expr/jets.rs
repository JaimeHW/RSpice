//! The Taylor jets a compiled time-derivative kernel builds.
//!
//! A time expression's derivatives come from Taylor coefficients in an
//! extended-exponent arithmetic, one jet per instruction. The jet rules live
//! with the bytecode's own derivative walk in `rspice-core-base`; a compiled
//! kernel calls them through a [`JetTape`] bound for its call, one call per
//! instruction in program order, so it computes the walk's bits by running
//! the walk's code.

use std::cell::Cell;
use std::ptr::NonNull;

/// One step of a time expression's jets: a leaf, a copy, or the rule of one
/// operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum JetOp {
    /// A value fixed in time, handed over as the first operand.
    Constant,
    /// Time itself, at the value handed over as the first operand.
    Time,
    /// Another step's jet again.
    Copy,
    Add,
    Subtract,
    Multiply,
    Divide,
    Pow,
    FunctionPow,
    Pwr,
    Pwrs,
    Atan2,
    Negate,
    Abs,
    Sqr,
    Sqrt,
    Exp,
    Ln,
    Log,
    Log10,
    Sin,
    Cos,
    Tan,
    Sinh,
    Cosh,
    Tanh,
    Asin,
    Acos,
    Atan,
    Asinh,
    Acosh,
    Atanh,
    /// One step of `min(…)`, folded left to right over its arguments: the
    /// step's own number again as the first operand after the first fold,
    /// and a lone argument as both operands.
    Min,
    /// One step of `max(…)`, as [`Self::Min`].
    Max,
}

impl JetOp {
    /// Every step, each at its own index.
    pub const ALL: [Self; 34] = [
        Self::Constant,
        Self::Time,
        Self::Copy,
        Self::Add,
        Self::Subtract,
        Self::Multiply,
        Self::Divide,
        Self::Pow,
        Self::FunctionPow,
        Self::Pwr,
        Self::Pwrs,
        Self::Atan2,
        Self::Negate,
        Self::Abs,
        Self::Sqr,
        Self::Sqrt,
        Self::Exp,
        Self::Ln,
        Self::Log,
        Self::Log10,
        Self::Sin,
        Self::Cos,
        Self::Tan,
        Self::Sinh,
        Self::Cosh,
        Self::Tanh,
        Self::Asin,
        Self::Acos,
        Self::Atan,
        Self::Asinh,
        Self::Acosh,
        Self::Atanh,
        Self::Min,
        Self::Max,
    ];

    /// How many other steps' jets this one reads.
    pub const fn arity(self) -> usize {
        match self {
            Self::Constant | Self::Time => 0,
            Self::Add
            | Self::Subtract
            | Self::Multiply
            | Self::Divide
            | Self::Pow
            | Self::FunctionPow
            | Self::Pwr
            | Self::Pwrs
            | Self::Atan2
            | Self::Min
            | Self::Max => 2,
            _ => 1,
        }
    }
}

/// The jets of one compiled time-derivative call.
pub trait JetTape {
    /// Apply step `op` as a kernel's jet call hands it over: `[status, step,
    /// first operand, second operand]`, where `step` is the step's own
    /// number, and an operand is the number of the step whose jet it reads,
    /// or for a leaf its value. A nonzero status is a failure an earlier
    /// step left: answer it unchanged and do nothing. Otherwise the new
    /// status: zero, or [`FAILED_JET_STATUS`] where the tape keeps a failure
    /// for its caller.
    fn apply(&mut self, op: JetOp, operands: &[f64]) -> f64;
}

/// The status of a step that failed, the failure kept by the tape.
pub const FAILED_JET_STATUS: f64 = 1.0;

/// What a jet call answers with no tape bound.
pub const UNBOUND_JET_STATUS: f64 = -1.0;

thread_local! {
    static TAPE: Cell<Option<NonNull<dyn JetTape + 'static>>> = const { Cell::new(None) };
}

/// Run `f` with `tape` as the tape the jet calls on this thread apply to.
pub fn with_jet_tape<R>(tape: &mut dyn JetTape, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<NonNull<dyn JetTape + 'static>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TAPE.with(|cell| cell.set(self.0));
        }
    }
    // SAFETY: only the lifetime is erased. The pointer is bound while `f`
    // runs and unbound before `tape`'s borrow ends, and a jet call reaches it
    // only from inside `f` on this thread.
    let tape: NonNull<dyn JetTape + 'static> = unsafe { std::mem::transmute(NonNull::from(tape)) };
    let _restore = Restore(TAPE.with(|cell| cell.replace(Some(tape))));
    f()
}

/// One jet call: step `op` over `operands`, applied to the tape bound on
/// this thread, or [`UNBOUND_JET_STATUS`] with none bound.
pub fn apply_jet(op: JetOp, operands: &[f64]) -> f64 {
    let Some(mut tape) = TAPE.with(Cell::get) else {
        return UNBOUND_JET_STATUS;
    };
    // Unbound while it applies, so the tape cannot be reached again from
    // inside its own call.
    TAPE.with(|cell| cell.set(None));
    // SAFETY: `with_jet_tape` keeps the tape alive and unaliased while it is
    // bound, and it is unbound for this call.
    let status = unsafe { tape.as_mut() }.apply(op, operands);
    TAPE.with(|cell| cell.set(Some(tape)));
    status
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Record(Vec<(JetOp, [f64; 4])>);

    impl JetTape for Record {
        fn apply(&mut self, op: JetOp, operands: &[f64]) -> f64 {
            self.0.push((op, operands.try_into().unwrap()));
            // Fail at step 2; pass an earlier failure on.
            if operands[0] != 0.0 {
                operands[0]
            } else if operands[1] == 2.0 {
                FAILED_JET_STATUS
            } else {
                0.0
            }
        }
    }

    #[test]
    fn a_jet_call_reaches_the_tape_bound_for_it_alone() {
        let unbound = [0.0, 0.0, 1.0, -1.0];
        assert_eq!(apply_jet(JetOp::Constant, &unbound), UNBOUND_JET_STATUS);
        let mut tape = Record(Vec::new());
        let status = with_jet_tape(&mut tape, || {
            let mut status = 0.0;
            for step in 0..4 {
                status = apply_jet(JetOp::ALL[step], &[status, step as f64, -1.0, -1.0]);
            }
            status
        });
        assert_eq!(status, FAILED_JET_STATUS);
        assert_eq!(tape.0.len(), 4);
        assert_eq!(tape.0[3], (JetOp::Add, [1.0, 3.0, -1.0, -1.0]));
        assert_eq!(apply_jet(JetOp::Constant, &unbound), UNBOUND_JET_STATUS);
    }

    #[test]
    fn every_step_sits_at_its_own_index() {
        for (index, op) in JetOp::ALL.into_iter().enumerate() {
            assert_eq!(op as usize, index);
        }
    }
}
