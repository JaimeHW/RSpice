//! Reuse a parameter-only prefix of a scalar value or Jacobian program.
//! Only the straight-line, unconditionally executed prefix is eligible. In
//! particular this cannot move a checked operation across a guard or cache a
//! time, voltage, temperature, analysis, variable, or operator-state read.
use super::{CompiledModel, Vm, VmContext, VmError, pure_parameter_arity};
use crate::codegen::BytecodeProgram;
use std::sync::Arc;

#[derive(Debug, Default, Copy, Clone)]
pub(super) struct Prefix {
    end: usize,
    result: f64,
}

#[derive(Debug, Default)]
pub(super) struct StampPrefixes {
    pub value: Prefix,
    pub jacobians: Box<[Prefix]>,
}

fn evaluate(vm: &mut Vm<'_>, program: &BytecodeProgram) -> Prefix {
    let mut prefix = Prefix::default();
    let code = &program.instructions;
    // A load or a single negation costs less than specializing the entry.
    if code.len() < 3
        || code[..3]
            .iter()
            .any(|op| pure_parameter_arity(op).is_none())
    {
        return prefix;
    }
    vm.stack.clear();
    for (index, op) in code.iter().enumerate() {
        if pure_parameter_arity(op).is_none() || vm.execute_instruction(op).is_err() {
            break;
        }
        // Cache a single stack operand. A non-finite result keeps its original
        // path and diagnostics. No failure here can poison the real evaluation.
        if index >= 2
            && let [value] = vm.stack.as_slice()
            && value.is_finite()
        {
            prefix = Prefix {
                end: index + 1,
                result: *value,
            };
        }
    }
    prefix
}

pub(super) fn prepare(
    model: &CompiledModel,
    context: &mut VmContext,
) -> Option<Arc<[StampPrefixes]>> {
    let mut vm = Vm::new(context);
    let mut entries = Vec::new();
    for (index, stamp) in model.stamp_programs.iter().enumerate() {
        let value = evaluate(&mut vm, &stamp.value_program);
        let mut jacobians = Vec::new();
        for (slot, derivative) in stamp.jacobian_programs.iter().enumerate() {
            let prefix = evaluate(&mut vm, &derivative.program);
            if prefix.end != 0 {
                jacobians.resize(slot, Prefix::default());
                jacobians.push(prefix);
            }
        }
        if value.end != 0 || !jacobians.is_empty() {
            entries.resize_with(index, StampPrefixes::default);
            entries.push(StampPrefixes {
                value,
                jacobians: jacobians.into_boxed_slice(),
            });
        }
    }
    if entries.is_empty() {
        return None;
    }
    entries.resize_with(model.stamp_programs.len(), StampPrefixes::default);
    Some(entries.into())
}

#[inline]
pub(super) fn run(
    vm: &mut Vm<'_>,
    program: &BytecodeProgram,
    prefix: Option<Prefix>,
) -> Result<f64, VmError> {
    let Some(prefix) = prefix.filter(|p| p.end != 0) else {
        return vm.execute(program);
    };
    if prefix.end == program.instructions.len() {
        return Ok(prefix.result);
    }
    vm.stack.clear();
    vm.stack.push(prefix.result);
    vm.execute_at(program, prefix.end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VerilogACompiler;
    use crate::device::VerilogADevice;

    #[test]
    fn shared_programs_keep_separate_prefixes_and_live_inputs() {
        let report = VerilogACompiler::default()
            .compile_runtime(
                "module coefficient(p,n); inout p,n; electrical p,n;
                 parameter real a=0.75, b=2.0;
                 analog I(p,n)<+(exp(a*b)+sin(a))*V(p,n)+V(p,n)*V(p,n);
                 endmodule",
                None,
            )
            .unwrap();
        let mut device = VerilogADevice::try_new_with_canonical_ir(
            "X",
            report.model,
            &report.canonical_ir,
            &[1, 2],
        )
        .unwrap();
        let mut other = device.clone();
        let stamp = |d: &mut VerilogADevice, x: f64| {
            let mut g = [0.; 4];
            let mut b = [0.; 2];
            d.try_stamp(&[x, -0.0], |r, c, v| g[2 * r + c] += v, |r, v| b[r] += v)
                .unwrap();
            (g.map(f64::to_bits), b.map(f64::to_bits))
        };
        let initial = stamp(&mut other, 0.25);
        for a in [1., -0., 2.125, -10., 0.75] {
            device.try_set_parameter("a", a).unwrap();
            assert!(device.stamp_prefixes.is_none());
            let before = stamp(&mut device, 0.25);
            device.try_resolve_parameter_defaults().unwrap();
            let entries = device.stamp_prefixes.as_ref().unwrap();
            assert!(entries[0].value.end > 0);
            assert!(entries[0].jacobians.iter().any(|p| p.end > 0));
            assert_eq!(stamp(&mut device, 0.25), before);
            let mut reference = device.clone();
            reference.stamp_prefixes = None;
            for v in [-1., -0., 0., 0.25, 1e-20, 2.] {
                assert_eq!(stamp(&mut device, v), stamp(&mut reference, v));
            }
            assert_eq!(stamp(&mut other, 0.25), initial);
        }
        other.clone_from(&device);
        assert_eq!(stamp(&mut other, 0.25), initial);
    }
}
