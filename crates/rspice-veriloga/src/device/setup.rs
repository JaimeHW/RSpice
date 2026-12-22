//! What configuring an instance computes: the bounds of its parameters, the
//! tolerances of its indirect equations, the operands its analog operators
//! read once, its declaration initializers and `analog initial`.
//!
//! None of it is inside a solve. It still runs the code the evaluation runs
//! on, so a build that compiles models interprets none of it.

use super::{Instruction, VerilogADevice, VmContext, VmError};
use super::{parameter_only_operands, trailing_operands};
use crate::codegen::{BytecodeProgram, CompiledModel};
use rspice_veriloga_runtime::AnalogEvaluationPhase;

/// One value a device computes while it is configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))),
    allow(dead_code)
)]
pub(crate) enum SetupValue {
    /// The `program`-th constraint program of `parameter`.
    Constraint { parameter: usize, program: usize },
    /// The absolute tolerance of branch source `.0`.
    EquationAbstol(usize),
    /// Operand `.0` of [`parameter_operands`].
    Operand(usize),
}

/// The code one instance configures itself with.
pub(super) struct SetupCode<'a> {
    model: &'a CompiledModel,
    #[cfg(feature = "native")]
    native: &'a crate::native::NativeModel,
    #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
    wasm: &'a crate::wasm_jit::WasmJitExecutable,
}

impl VerilogADevice {
    /// The code configuring this instance, and the state it configures.
    pub(super) fn setup(&mut self) -> (SetupCode<'_>, &CompiledModel, &mut VmContext) {
        (
            SetupCode {
                model: &self.model,
                #[cfg(feature = "native")]
                native: &self.native_model,
                #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
                wasm: &self.wasm_jit_model,
            },
            &self.model,
            &mut self.context,
        )
    }

    /// [`Self::setup`]'s code, for a caller with a context of its own.
    pub(super) fn setup_code(&self) -> SetupCode<'_> {
        SetupCode {
            model: &self.model,
            #[cfg(feature = "native")]
            native: &self.native_model,
            #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
            wasm: &self.wasm_jit_model,
        }
    }
}

impl SetupCode<'_> {
    fn hold_variables(&self, context: &mut VmContext) {
        if context.variables.len() < self.model.num_variables {
            context.variables.resize(self.model.num_variables, 0.0);
        }
    }

    /// The value of `value`, whose bytecode is `program`.
    #[cfg(feature = "native")]
    pub(super) fn value(
        &self,
        value: SetupValue,
        _program: &[Instruction],
        context: &mut VmContext,
    ) -> Result<f64, VmError> {
        self.hold_variables(context);
        VerilogADevice::ensure_native_prelude_slots(context, self.native)?;
        VerilogADevice::validate_native_storage(context, self.native)?;
        let ctx = crate::native::EvalContext::from_vm_context(context);
        ctx.clear_runtime_error();
        let result = self
            .native
            .run_setup_value(value, &ctx, context.variables.as_ptr())
            .ok_or_else(|| VmError::NativeJit(format!("missing native setup entry {value:?}")))?;
        match ctx.take_native_runtime_error() {
            Some(error) => Err(setup_error(error)),
            None => Ok(result),
        }
    }

    #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
    pub(super) fn value(
        &self,
        value: SetupValue,
        _program: &[Instruction],
        context: &mut VmContext,
    ) -> Result<f64, VmError> {
        self.hold_variables(context);
        self.wasm.run_setup_value(value, context)
    }

    #[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
    pub(super) fn value(
        &self,
        _value: SetupValue,
        program: &[Instruction],
        context: &mut VmContext,
    ) -> Result<f64, VmError> {
        super::Vm::new(context).execute(&BytecodeProgram {
            instructions: program.to_vec(),
        })
    }

    /// Run the steps of one cold pre-simulation phase.
    pub(super) fn initialize(
        &self,
        phase: AnalogEvaluationPhase,
        context: &mut VmContext,
    ) -> Result<(), VmError> {
        self.hold_variables(context);
        #[cfg(feature = "native")]
        {
            VerilogADevice::ensure_native_prelude_slots(context, self.native)?;
            VerilogADevice::validate_native_storage(context, self.native)?;
            let ctx = crate::native::EvalContext::from_vm_context(context);
            ctx.clear_runtime_error();
            self.native
                .run_initialization(phase, &ctx, context.variables.as_mut_ptr());
            match ctx.take_native_runtime_error() {
                Some(error) => Err(setup_error(error)),
                None => Ok(()),
            }
        }
        #[cfg(all(not(feature = "native"), feature = "wasm-jit", target_arch = "wasm32"))]
        {
            self.wasm.run_initialization(phase, context)
        }
        #[cfg(not(any(feature = "native", all(feature = "wasm-jit", target_arch = "wasm32"))))]
        {
            let mut vm = super::Vm::new(context);
            for step in self.model.initialization_steps(phase) {
                VerilogADevice::execute_assignment_steps(&mut vm, &[], std::slice::from_ref(step))?;
            }
            Ok(())
        }
    }
}

/// What an entry that ran and failed says. The entry was built, so whatever
/// it refused is the model's own operation and not the compiler's.
#[cfg(feature = "native")]
fn setup_error(error: crate::native::NativeRuntimeError) -> VmError {
    match VerilogADevice::native_runtime_error_to_vm(error) {
        VmError::NativeJit(message) => VmError::InvalidRuntimeOperation(message),
        error => error,
    }
}

/// An `idtmod` or `absdelay` in a program, where its operands that read only
/// constants and parameters are: `idtmod`'s modulus and offset, when both
/// are such operands, and `absdelay`'s bound, with its delay when that is
/// one too.
pub(super) struct OperandSite<'m> {
    pub(super) instruction: &'m Instruction,
    /// What the program runs before the operator.
    pub(super) before: &'m [Instruction],
    /// Each operand's place in [`parameter_operands`] and its instructions,
    /// in the order the operator takes them.
    pub(super) operands: [Option<(usize, &'m [Instruction])>; 2],
}

/// Visit every `idtmod` and `absdelay` of the module, in program order.
pub(super) fn for_each_operand_site(
    model: &CompiledModel,
    visit: &mut impl FnMut(OperandSite<'_>),
) {
    let mut next = 0;
    VerilogADevice::for_each_bytecode_program(model, false, &mut |program, _| {
        for (at, instruction) in program.instructions.iter().enumerate() {
            let before = &program.instructions[..at];
            let (first, second) = match instruction {
                Instruction::IdtModState(_) => {
                    match parameter_only_operands(before, 2).as_deref() {
                        Some(&[modulus, offset]) => (Some(modulus), Some(offset)),
                        _ => (None, None),
                    }
                }
                Instruction::AbsDelayState(_) => (None, None),
                Instruction::AbsDelayStateMax(_) => match delay_operands(before, 2).as_deref() {
                    Some(&[delay, bound]) if parameter_only_operands(bound, 1).is_some() => (
                        parameter_only_operands(delay, 1).map(|_| delay),
                        Some(bound),
                    ),
                    _ => (None, None),
                },
                _ => continue,
            };
            visit(OperandSite {
                instruction,
                before,
                operands: [first, second].map(|operand| {
                    operand.map(|instructions| {
                        next += 1;
                        (next - 1, instructions)
                    })
                }),
            });
        }
    });
}

/// The last `count` operands before an `absdelay`, which may read time and
/// the terminals.
pub(super) fn delay_operands(before: &[Instruction], count: usize) -> Option<Vec<&[Instruction]>> {
    trailing_operands(before, count, |op| {
        matches!(op, Instruction::PushTime | Instruction::PushVoltage(..))
    })
}

/// The programs of every operand an [`OperandSite`] places.
#[cfg(any(feature = "native", feature = "wasm-jit"))]
pub(crate) fn parameter_operands(model: &CompiledModel) -> Vec<BytecodeProgram> {
    let mut programs = Vec::new();
    for_each_operand_site(model, &mut |site| {
        for (_, instructions) in site.operands.into_iter().flatten() {
            programs.push(BytecodeProgram {
                instructions: instructions.to_vec(),
            });
        }
    });
    programs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codegen::state_renumbering::for_each_program_mut;

    /// Two sites on one slot give it a wrap only when they compute the same.
    #[test]
    fn a_shared_slot_wraps_only_where_its_sites_agree() {
        for (modulus, expected) in [("k*5", Some((1.5, 0.3))), ("k*4", None)] {
            let report = crate::VerilogACompiler::default()
                .compile_runtime(
                    &format!(
                        "module phase(p,n); inout p,n; electrical p,n; parameter real k=0.3;
                        analog I(p,n)<+idtmod(V(p,n),0,k*5,k)+idtmod(V(p,n),0,{modulus},k);
                        endmodule"
                    ),
                    None,
                )
                .unwrap();
            let mut model = report.model;
            let mut shared = None;
            for_each_program_mut(&mut model, &mut |program| {
                for instruction in &mut program.instructions {
                    if let Instruction::IdtModState(slot) = instruction {
                        *slot = *shared.get_or_insert(*slot);
                    }
                }
            });
            let device = VerilogADevice::try_new_with_canonical_ir(
                "X",
                model,
                &report.canonical_ir,
                &[1, 0],
            )
            .unwrap();
            assert_eq!(
                device.idtmod_wraps(),
                [(shared.unwrap(), expected)],
                "{modulus}"
            );
        }
    }
}
