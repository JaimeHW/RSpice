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
use rspice_veriloga_runtime::spice_expr::JetTape;
use std::fmt::Debug;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

/// How a host that compiles kernels installs one on a program an analysis
/// specialized for itself, such as a source's expression with its constants
/// folded for breakpoint scheduling: the program, holding its source tree,
/// and the dialect and logarithm domain it evaluates in. `rspice-core`
/// registers it when it builds a circuit on such a host.
#[doc(hidden)]
pub type ValueKernelInstaller = fn(
    &mut CompiledExpr,
    crate::config::ExpressionDialect,
    rspice_veriloga_runtime::spice_expr::LogarithmDomain,
);

static VALUE_KERNELS: OnceLock<ValueKernelInstaller> = OnceLock::new();

/// Register how this host installs a kernel on an analysis's own program.
#[doc(hidden)]
pub fn register_value_kernel_installer(installer: ValueKernelInstaller) {
    let _ = VALUE_KERNELS.set(installer);
}

/// The installer registered for an analysis's own programs, when this host
/// compiles kernels.
pub(super) fn value_kernel_installer() -> Option<ValueKernelInstaller> {
    VALUE_KERNELS.get().copied()
}

/// A compiled form of one [`CompiledExpr`], bound to that program's inputs.
///
/// Every method may decline with `None`, and the caller then evaluates the
/// program as it always has: a kernel compiled for one dialect or logarithm
/// domain declines a context of another, and a kernel that does not compile a
/// derivative family declines that family. A kernel declines before it
/// changes any state.
pub trait ExpressionKernel: Debug + Send + Sync {
    /// Bind a separate program whose imposed DC drops are explicit inputs.
    /// Only a source using this projection needs the second kernel.
    fn compile_dc_projection(&self, _program: &CompiledExpr) -> Option<ExprKernelRef> {
        None
    }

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

    /// [`Self::execute_raw`] and, in the same call, the program's partial
    /// against each of its inputs, written as the derivative evaluator's
    /// `Node` or `Branch` derivative reads as an ordinary double, before any
    /// boundary rule: one per node voltage into `node_partials`, in
    /// `node_map` order, and one per branch current into `branch_partials`,
    /// in `branch_map` order.
    ///
    /// Declines where [`Self::execute_raw`] would.
    fn linearize(
        &self,
        program: &CompiledExpr,
        context: &Context<'_>,
        sdt: &mut [SdtState],
        node_partials: &mut [Value],
        branch_partials: &mut [Value],
    ) -> Option<Linearized>;

    /// What the derivative evaluator returns for the program's source tree at
    /// `context` toward each target of a physical event solve, into
    /// `derivatives`: one per node input as `PhysicalNode`, in `node_map`
    /// order, then one per branch input as `PhysicalBranch`, in `branch_map`
    /// order, then one for `Time`, each `None` where the evaluator abandons
    /// it. `context.target` is not read.
    ///
    /// Declines, writing nothing, where it does not compile these targets.
    fn physical(
        &self,
        context: &BehavioralDerivativeContext<'_>,
        derivatives: &mut [Option<Derivative>],
    ) -> Option<()> {
        let _ = (context, derivatives);
        record_kernel_decline(KernelDecline::Family);
        None
    }

    /// The running rounding-error bound of [`Self::execute_raw`]'s value at
    /// `context`, by the rules [`Vm::rounding_bound`](super::Vm::rounding_bound)
    /// applies instruction by instruction, from a companion compiled with
    /// the kernel. `sdt` is the accepted state, read and never written.
    ///
    /// `None`, the default, from a kernel compiled without the companion: the
    /// caller then has no bound and adds no rounding floor, and never falls
    /// back to the bytecode.
    fn rounding_bound(
        &self,
        program: &CompiledExpr,
        context: &Context<'_>,
        sdt: &[SdtState],
    ) -> Option<Value> {
        let _ = (program, context, sdt);
        None
    }

    /// Run `program`'s time-derivative steps at `context`, with `tape` bound
    /// for their jet calls, as
    /// [`TimeDerivatives::evaluate`](super::TimeDerivatives::evaluate)
    /// walks the bytecode: the status the last step returned, then the VM's
    /// raw value at `context`. `None`, the default, having applied no step,
    /// from a kernel with no such steps for `context`; the caller then walks
    /// the bytecode.
    fn time_jets(
        &self,
        program: &CompiledExpr,
        context: &Context<'_>,
        tape: &mut dyn JetTape,
    ) -> Option<(Value, Value)> {
        let _ = (program, context, tape);
        None
    }

    /// `program`'s time derivatives at `context` through the order
    /// `derivatives` has room for, as
    /// [`TimeDerivatives::evaluate`](super::TimeDerivatives::evaluate)
    /// computes them before it replaces the value, with their arithmetic
    /// compiled inline: `Some(Some(raw))`, the derivatives written and the
    /// VM's raw value at `context`, where every step stayed on the ordinary
    /// path that arithmetic reproduces; `Some(None)` where one left it, and
    /// `derivatives` holds nothing to read. `None`, the default, from a
    /// kernel with no such derivatives for `context`.
    fn time_taylor(
        &self,
        program: &CompiledExpr,
        context: &Context<'_>,
        derivatives: &mut [Value],
    ) -> Option<Option<Value>> {
        let _ = (program, context, derivatives);
        None
    }
}

/// What [`ExpressionKernel::linearize`] computed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Linearized {
    /// The value [`ExpressionKernel::execute_raw`] returns.
    pub value: Value,
    /// What the partials it wrote are.
    pub partials: Partials,
}

/// Whether a kernel's partials stand for the derivative evaluator's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Partials {
    /// Every partial is the evaluator's derivative.
    Computed,
    /// The evaluator abandons every input's derivative here.
    Abandoned,
}

/// A shared handle to an installed kernel.
pub type ExprKernelRef = Arc<dyn ExpressionKernel>;

/// Why an installed kernel left an evaluation to the evaluator it stands in
/// for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum KernelDecline {
    /// The context's dialect or logarithm domain is not the one the kernel
    /// was compiled for.
    Context,
    /// The context holds fewer node or branch values than the program reads.
    Inputs,
    /// A derivative left the ordinary doubles, and the kernel of the extended
    /// range did not compile.
    Wide,
    /// The derivative target is of a family the kernel does not compile.
    Family,
}

impl KernelDecline {
    /// Every reason, in [`kernel_declines`] order.
    pub const ALL: [Self; 4] = [Self::Context, Self::Inputs, Self::Wide, Self::Family];
}

static DECLINES: [AtomicU64; KernelDecline::ALL.len()] = [const { AtomicU64::new(0) }; 4];

/// Count one decline for `reason`.
#[inline]
#[doc(hidden)]
pub fn record_kernel_decline(reason: KernelDecline) {
    DECLINES[reason as usize].fetch_add(1, Ordering::Relaxed);
}

/// How many times this process's kernels declined, by reason, in
/// [`KernelDecline::ALL`] order.
#[doc(hidden)]
pub fn kernel_declines() -> [u64; KernelDecline::ALL.len()] {
    std::array::from_fn(|index| DECLINES[index].load(Ordering::Relaxed))
}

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

        fn linearize(
            &self,
            _: &CompiledExpr,
            _: &Context<'_>,
            _: &mut [SdtState],
            node_partials: &mut [Value],
            branch_partials: &mut [Value],
        ) -> Option<Linearized> {
            let value = self.0?;
            node_partials.fill(value);
            branch_partials.fill(value);
            Some(Linearized {
                value,
                partials: Partials::Computed,
            })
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
