//! The kernel installed on one behavioural expression's program.

use super::lower::{Abandon, Layout, variable};
use crate::Value;
use crate::config::ExpressionDialect;
use crate::expr::behavioral_derivative::{BehavioralDerivativeContext, DerivativeTarget};
use crate::expr::{
    CompiledExpr, Context, Derivative, ExpressionKernel, KernelDecline, Linearized,
    LogarithmDomain, LookupTable, Partials, SdtState, record_kernel_decline,
};
use rspice_veriloga::spice_kernel::{Arrays, KnotTable, NativeKernels, RunError, Tables};
use std::cell::RefCell;
use std::sync::Arc;

/// One shape's two compiled entries, shared by every expression of that
/// shape.
#[derive(Debug)]
pub(super) struct CompiledShape {
    pub(super) kernels: Arc<NativeKernels>,
    /// The value entry's index in `kernels`; the linearization entry
    /// follows it.
    pub(super) value: usize,
    pub(super) layout: Layout,
    /// The `sdt` occurrences whose trial state the entries write.
    pub(super) sdt: Box<[usize]>,
}

/// A compiled shape bound to one expression's literals.
#[derive(Debug)]
pub(super) struct InstalledKernel {
    pub(super) shape: Arc<CompiledShape>,
    pub(super) pool: Box<[f64]>,
    pub(super) knots: Box<[KnotTable]>,
    pub(super) dialect: ExpressionDialect,
    pub(super) domain: LogarithmDomain,
}

thread_local! {
    /// The variables of the call in flight: the context, then the outputs.
    static VARIABLES: RefCell<Vec<f64>> = const { RefCell::new(Vec::new()) };
}

/// What one call reads besides its literals.
struct Point<'a> {
    nodes: &'a [Value],
    branches: &'a [Value],
    time: Value,
    frequency: Value,
    temperature: Value,
    gmin: Value,
    small_signal: Value,
    tables: &'a [LookupTable],
}

impl InstalledKernel {
    fn layout(&self) -> &Layout {
        &self.shape.layout
    }

    /// Whether this kernel computes for `dialect` and `domain`, counting the
    /// decline where it does not.
    fn accepts(&self, dialect: ExpressionDialect, domain: LogarithmDomain) -> bool {
        if dialect != self.dialect || domain != self.domain {
            record_kernel_decline(KernelDecline::Context);
            return false;
        }
        true
    }

    /// Run entry `entry` at `point` with `sdt`'s accepted history, leave its
    /// trial state in `sdt`, then hand the variables, outputs included, and
    /// whether a derivative went wide, to `read`. `None`, the decline
    /// counted and nothing changed, when the point holds fewer node or
    /// branch values than the kernel reads.
    fn run<R>(
        &self,
        entry: usize,
        variables: usize,
        point: &Point<'_>,
        sdt: &mut [SdtState],
        read: impl FnOnce(&[f64], bool) -> R,
    ) -> Option<R> {
        let layout = self.layout();
        VARIABLES.with(|cell| {
            let mut buffer = cell.borrow_mut();
            if buffer.len() < variables {
                buffer.resize(variables, 0.0);
            }
            let buffer = &mut buffer[..variables];
            buffer[variable::TIME] = point.time;
            buffer[variable::FREQUENCY] = point.frequency;
            buffer[variable::TEMPERATURE] = point.temperature;
            buffer[variable::GMIN] = point.gmin;
            buffer[variable::THERMAL_VOLTAGE] = crate::constants::thermal_voltage(
                crate::constants::celsius_to_kelvin(point.temperature),
            );
            buffer[variable::SMALL_SIGNAL] = point.small_signal;
            for index in 0..layout.sdt {
                let state = sdt.get(index).copied().unwrap_or_default();
                let base = variable::SDT + 3 * index;
                buffer[base] = state.accepted_time;
                buffer[base + 1] = state.accepted_input;
                buffer[base + 2] = state.accepted_integral;
            }
            let status = self.shape.kernels.run(
                entry,
                Arrays {
                    nodes: point.nodes,
                    branches: point.branches,
                    parameters: &self.pool,
                    variables: &mut *buffer,
                    tables: Tables {
                        lookups: point.tables,
                        knots: &self.knots,
                    },
                },
            );
            match status {
                Err(RunError::Short) => {
                    record_kernel_decline(KernelDecline::Inputs);
                    None
                }
                status => {
                    for &index in &self.shape.sdt {
                        if let Some(state) = sdt.get_mut(index) {
                            let slot = layout.sdt_trial(index);
                            state.trial_input = buffer[slot];
                            state.trial_integral = buffer[slot + 1];
                        }
                    }
                    Some(read(buffer, status.is_err()))
                }
            }
        })
    }

    fn point<'a>(program: &'a CompiledExpr, context: &'a Context<'_>) -> Point<'a> {
        Point {
            nodes: context.voltages,
            branches: context.currents,
            time: context.time,
            frequency: context.frequency,
            temperature: context.temperature,
            gmin: context.gmin,
            small_signal: program.small_signal_value(),
            tables: &program.lookup_tables,
        }
    }
}

impl ExpressionKernel for InstalledKernel {
    fn execute_raw(
        &self,
        program: &CompiledExpr,
        context: &Context<'_>,
        sdt: &mut [SdtState],
    ) -> Option<Value> {
        if !self.accepts(context.expression_dialect, context.logarithm_domain()) {
            return None;
        }
        let layout = *self.layout();
        let point = Self::point(program, context);
        self.run(
            self.shape.value,
            layout.value_variables(),
            &point,
            sdt,
            |outputs, _| outputs[layout.value()],
        )
    }

    fn derivative(
        &self,
        context: &BehavioralDerivativeContext<'_>,
    ) -> Option<Option<(Value, Derivative)>> {
        let layout = *self.layout();
        let lane = match context.target {
            DerivativeTarget::Node(index) if index < layout.nodes => index,
            DerivativeTarget::Branch(index) if index < layout.branches => layout.nodes + index,
            DerivativeTarget::Node(_) | DerivativeTarget::Branch(_) => {
                // A target no input of the expression is; no linearization
                // asks for one.
                record_kernel_decline(KernelDecline::Inputs);
                return None;
            }
            _ => {
                record_kernel_decline(KernelDecline::Family);
                return None;
            }
        };
        if !self.accepts(context.expression_dialect, context.logarithm_domain) {
            return None;
        }
        if layout.abandon == Abandon::Always {
            return Some(None);
        }
        let point = Point {
            nodes: context.node_values,
            branches: context.branch_values,
            time: context.time,
            frequency: context.frequency,
            temperature: context.temperature,
            gmin: context.gmin,
            small_signal: context.program.small_signal_value(),
            tables: &context.program.lookup_tables,
        };
        self.run(
            self.shape.value + 1,
            layout.linearize_variables(),
            &point,
            &mut [],
            |outputs, wide| {
                if layout.abandon == Abandon::AtRuntime && outputs[layout.abandon_flag()] != 0.0 {
                    return Some(None);
                }
                if wide {
                    record_kernel_decline(KernelDecline::Wide);
                    return None;
                }
                Some(Some((
                    outputs[layout.walked_value()],
                    Derivative::from(outputs[layout.partials() + lane]),
                )))
            },
        )?
    }

    fn linearize(
        &self,
        program: &CompiledExpr,
        context: &Context<'_>,
        sdt: &mut [SdtState],
        node_partials: &mut [Value],
        branch_partials: &mut [Value],
    ) -> Option<Linearized> {
        let layout = *self.layout();
        if node_partials.len() != layout.nodes || branch_partials.len() != layout.branches {
            record_kernel_decline(KernelDecline::Inputs);
            return None;
        }
        if !self.accepts(context.expression_dialect, context.logarithm_domain()) {
            return None;
        }
        let point = Self::point(program, context);
        self.run(
            self.shape.value + 1,
            layout.linearize_variables(),
            &point,
            sdt,
            |outputs, wide| {
                let value = outputs[layout.value()];
                let abandoned = match layout.abandon {
                    Abandon::Never => false,
                    Abandon::Always => true,
                    Abandon::AtRuntime => outputs[layout.abandon_flag()] != 0.0,
                };
                let partials = if abandoned {
                    Partials::Abandoned
                } else if wide {
                    record_kernel_decline(KernelDecline::Wide);
                    Partials::Wide
                } else {
                    let lanes = &outputs[layout.partials()..];
                    node_partials.copy_from_slice(&lanes[..layout.nodes]);
                    branch_partials
                        .copy_from_slice(&lanes[layout.nodes..layout.nodes + layout.branches]);
                    Partials::Computed
                };
                Linearized { value, partials }
            },
        )
    }
}
