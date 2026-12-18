//! Compiled forms of behavioural expressions, and where the evaluators hand
//! an expression to one.
//!
//! A kernel is installed on a [`CompiledExpr`] by whoever builds the circuit
//! (`rspice-core`, which sees the compiler); the evaluators here only ask the
//! program for it. [`Vm::execute`](super::Vm::execute) runs an installed
//! kernel instead of the bytecode, and
//! [`eval_behavioral_expr_with_derivative`](super::behavioral_derivative::eval_behavioral_expr_with_derivative)
//! asks it for the derivative of the program's own source tree. A kernel
//! answers bit for bit as the evaluator it stands in for would, so nothing
//! downstream can tell which of the two ran.

use super::behavioral_derivative::BehavioralDerivativeContext;
use super::{CompiledExpr, Context, Derivative, SdtState};
use crate::Value;
use std::fmt::Debug;
use std::sync::Arc;

/// A compiled form of one [`CompiledExpr`], bound to that program's inputs.
///
/// Every method may decline with `None`, and the caller then evaluates the
/// program as it always has: a kernel compiled for one dialect or logarithm
/// domain declines a context of another, and a kernel that does not compile a
/// derivative family declines that family. A kernel declines before it
/// changes any state.
pub trait ExpressionKernel: Debug + Send + Sync {
    /// What the bytecode VM's raw evaluation of `program` returns at
    /// `context`, before Xyce's boundary rule, leaving `sdt` exactly as the
    /// VM leaves its trial state. `sdt` holds a slot for each of the
    /// program's `sdt` occurrences.
    fn execute_raw(
        &self,
        program: &CompiledExpr,
        context: &Context<'_>,
        sdt: &mut [SdtState],
    ) -> Option<Value>;

    /// What the derivative evaluator returns for the program's source tree at
    /// `context`, including its `None` for an abandoned derivative.
    fn derivative(
        &self,
        context: &BehavioralDerivativeContext<'_>,
    ) -> Option<Option<(Value, Derivative)>>;
}

/// A shared handle to an installed kernel.
pub type ExprKernelRef = Arc<dyn ExpressionKernel>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expr::behavioral_derivative::{
        DerivativeTarget, eval_behavioral_expr_with_derivative,
    };
    use crate::expr::{LogarithmDomain, Vm, compile_shared, parse_expression_strict};

    /// Answers `value` and checks the `sdt` slots it is handed, or declines.
    #[derive(Debug)]
    struct Fixed(Option<Value>);

    impl ExpressionKernel for Fixed {
        fn execute_raw(
            &self,
            program: &CompiledExpr,
            _: &Context<'_>,
            sdt: &mut [SdtState],
        ) -> Option<Value> {
            assert!(sdt.len() >= program.sdt_count);
            self.0
        }

        fn derivative(
            &self,
            _: &BehavioralDerivativeContext<'_>,
        ) -> Option<Option<(Value, Derivative)>> {
            self.0.map(|value| Some((value, Derivative::from(value))))
        }
    }

    fn derivative_of(tree: &crate::expr::Expr, program: &CompiledExpr, voltage: Value) -> Value {
        eval_behavioral_expr_with_derivative(
            tree,
            &BehavioralDerivativeContext {
                program,
                node_values: &[voltage],
                branch_values: &[],
                time: 0.0,
                frequency: 0.0,
                temperature: 27.0,
                gmin: 1.0e-12,
                expression_dialect: Default::default(),
                logarithm_domain: LogarithmDomain::Ieee,
                target: DerivativeTarget::Node(0),
            },
        )
        .expect("differentiable")
        .1
        .binary64()
    }

    #[test]
    fn an_installed_kernel_answers_for_its_own_program_and_a_declining_one_changes_nothing() {
        let source = Arc::new(parse_expression_strict("3*v(a)").unwrap());
        let mut program = compile_shared(&source);
        let voltages = [2.0];
        let context = Context::transient(&voltages, &[], 1.0e-9);
        let bytecode = Vm::new().execute(&program, &context);
        let walked = derivative_of(&source, &program, 2.0);
        assert_eq!(walked, 3.0);

        program.install_kernel(Arc::new(Fixed(Some(42.0))));
        assert_eq!(Vm::new().execute(&program, &context), 42.0);
        assert_eq!(derivative_of(&source, &program, 2.0), 42.0);
        // An equal tree that is not the program's own allocation, and any
        // subtree, are still walked.
        let copy = (*source).clone();
        assert_eq!(derivative_of(&copy, &program, 2.0), walked);

        program.install_kernel(Arc::new(Fixed(None)));
        assert_eq!(
            Vm::new().execute(&program, &context).to_bits(),
            bytecode.to_bits()
        );
        assert_eq!(derivative_of(&source, &program, 2.0), walked);
    }

    #[test]
    fn a_kernel_is_handed_a_slot_for_every_sdt_occurrence() {
        let source = Arc::new(parse_expression_strict("sdt(v(a))+sdt(2*v(a))").unwrap());
        let mut program = compile_shared(&source);
        assert_eq!(program.sdt_count, 2);
        program.install_kernel(Arc::new(Fixed(Some(1.0))));
        let mut vm = Vm::new();
        assert_eq!(
            vm.execute(&program, &Context::transient(&[2.0], &[], 1.0)),
            1.0
        );
        assert_eq!(vm.accepted_sdt_history(2).len(), 2);
    }
}
