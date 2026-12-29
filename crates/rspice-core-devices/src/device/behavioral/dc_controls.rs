//! Recover a directly imposed DC voltage inside a nonlinear B expression.
//! A projected input is local to the expression, never a new circuit unknown.
//! The extra program is prepared only if a subtraction actually lost bits.

use super::*;

#[derive(Clone, Copy, Debug)]
enum Source {
    Voltage(usize),
    Current(usize),
}

#[derive(Clone, Copy, Debug)]
pub struct DcControl {
    source: Source,
    local: [usize; 2],
    pub terminals: [usize; 2],
}

impl BehavioralSources {
    #[doc(hidden)]
    pub fn dc_controls(&self, mut visit: impl FnMut(DcControl)) {
        let mut scan = |source, program: &CompiledExpr, bindings: &[Option<usize>]| {
            if bindings.len() < 2 || !is_memoryless(program) {
                return;
            }
            for ops in program.instructions.windows(3) {
                if let [
                    Instruction::LoadVoltage(p),
                    Instruction::LoadVoltage(n),
                    Instruction::Sub,
                ] = ops
                    && let (Some(a), Some(b)) = (bindings[*p], bindings[*n])
                    && a != b
                {
                    visit(DcControl {
                        source,
                        local: [*p, *n],
                        terminals: [a + 1, b + 1],
                    });
                }
            }
        };
        for (i, v) in self.voltage_sources.iter().enumerate() {
            scan(Source::Voltage(i), &v.program, &v.node_bindings);
        }
        for (i, c) in self.current_sources.iter().enumerate() {
            scan(Source::Current(i), &c.program, &c.node_bindings);
        }
    }

    #[doc(hidden)]
    pub fn hold_dc_control(&mut self, control: DcControl, held: Option<([Value; 2], Value)>) {
        let (plan, name, ast, program) = match control.source {
            Source::Voltage(i) => {
                let v = &mut self.voltage_sources[i];
                (&mut v.dc_inputs, &v.name, &v.ast, &v.program)
            }
            Source::Current(i) => {
                let c = &mut self.current_sources[i];
                (&mut c.dc_inputs, &c.name, &c.ast, &c.program)
            }
        };
        if held.is_some() && plan.is_none() {
            *plan = Some(Arc::new(Projection::new(name, ast, program)));
        }
        if let Some(plan) = plan
            && let Some(pair) = Arc::make_mut(plan)
                .pairs
                .iter_mut()
                .find(|pair| pair.local == control.local)
        {
            pair.held = held;
        }
    }
}

#[derive(Debug, Clone)]
struct Pair {
    local: [usize; 2],
    held: Option<([Value; 2], Value)>,
}

// Keep the bound program across rollback images. Clones share it until
// one of them changes a held input or computes its own tangent.
#[derive(Debug, Clone)]
pub(super) struct Projection {
    // Reuse the ordinary evaluator including all dialect and derivative
    // fallbacks. This inner program is never linked to any circuit drives.
    expression: BehavioralCurrentSource,
    pairs: Vec<Pair>,
    inputs: Vec<Value>,
    correction: Value,
}

impl Projection {
    fn new(name: &str, ast: &Expr, program: &CompiledExpr) -> Self {
        let nodes = program.node_map.len();
        let offset = nodes + program.branch_map.len();
        let mut pairs = Vec::new();
        let mut local = ast.clone();
        replace_pairs(&mut local, program, &mut pairs);
        let mut expression = BehavioralCurrentSource::from_expression(name.into(), 0, 0, local);
        if program.small_signal_value() != 0. {
            expression.enter_small_signal_analysis();
        }
        expression
            .bind_references(
                |node| {
                    program.node_map.get(node).map(|i| i + 1).or_else(|| {
                        let i = node.strip_prefix('\0')?.parse::<usize>().ok()?;
                        (i < pairs.len()).then_some(offset + i + 1)
                    })
                },
                |branch| BehavioralBranchResolution::Branch(nodes + program.branch_map[branch]),
            )
            .expect("projected references come from a bound program");
        if let Some(kernel) = program.kernel()
            && let Some(projected) = kernel.compile_dc_projection(&expression.program)
        {
            Arc::make_mut(&mut expression.program).install_kernel(projected);
        }
        let inputs = vec![0.; offset + pairs.len()];
        Self {
            expression,
            pairs,
            inputs,
            correction: 0.,
        }
    }

    pub(super) fn active(&self) -> bool {
        self.pairs.iter().any(|pair| pair.held.is_some())
    }

    pub(super) fn linearize(
        &mut self,
        context: Context<'_>,
        jacobian: bool,
        nodes: &mut [Value],
        branches: &mut [Value],
    ) -> Result<(Value, Value), BehavioralEvaluationError> {
        let voltages = context.voltages;
        let offset = nodes.len() + branches.len();
        self.inputs[..nodes.len()].copy_from_slice(voltages);
        self.inputs[nodes.len()..offset].copy_from_slice(context.currents);
        for (input, pair) in self.inputs[offset..].iter_mut().zip(&self.pairs) {
            let [a, b] = pair.local.map(|i| voltages[i]);
            *input = match pair.held {
                Some((anchor, value)) if anchor == [a, b] => value,
                _ => a - b,
            };
        }
        let expr = &mut self.expression;
        // Directly driven controls often keep the same value throughout
        // Newton. Reuse only the local tangent. The rounded terminal
        // coordinates, and thus the correction below, can still change.
        if expr.linearized_at.map(Value::to_bits) != Some(context.time.to_bits())
            || expr.frequency.to_bits() != context.frequency.to_bits()
            || expr.temperature.to_bits() != context.temperature.to_bits()
            || expr.gmin.to_bits() != context.gmin.to_bits()
            || expr.expression_dialect != context.expression_dialect
            || expr.jacobian != jacobian
            || !expr.holds_inputs_of(&self.inputs)
        {
            expr.frequency = context.frequency;
            expr.temperature = context.temperature;
            expr.gmin = context.gmin;
            if expr.expression_dialect != context.expression_dialect {
                expr.set_expression_dialect(context.expression_dialect);
            }
            expr.jacobian = jacobian;
            expr.linearize_expression(&self.inputs, context.time)?;
        }
        let value = expr.linearized_value;
        let affine = expr.linearized_affine;
        let mut correction = value;
        nodes.fill(0.);
        branches.fill(0.);
        for (i, slope) in expr.linearized_partials() {
            if i < nodes.len() {
                nodes[i] += slope;
            } else if i < offset {
                branches[i - nodes.len()] += slope;
            } else {
                let [p, n] = self.pairs[i - offset].local;
                nodes[p] += slope;
                nodes[n] -= slope;
                // The correction solve already enforces dVp-dVn =
                // drive - (Vp-Vn). Remove that part of the tangent once.
                let delta = self.inputs[i] - (voltages[p] - voltages[n]);
                correction = (-slope).mul_add(delta, correction);
            }
        }
        self.correction = correction;
        Ok((value, affine))
    }
}

pub(super) fn correction_value(plan: &Option<Arc<Projection>>, value: Value) -> Value {
    match plan {
        Some(plan) if plan.active() => plan.correction,
        _ => value,
    }
}

fn replace_pairs(expr: &mut Expr, program: &CompiledExpr, pairs: &mut Vec<Pair>) {
    match expr {
        Expr::Binary { op, left, right } => {
            if matches!(op, BinaryOp::Sub)
                && let (Expr::NodeVoltage(a), Expr::NodeVoltage(b)) = (&**left, &**right)
                && let (Some(&p), Some(&n)) = (program.node_map.get(a), program.node_map.get(b))
                && p != n
            {
                let local = [p, n];
                let i = pairs
                    .iter()
                    .position(|pair| pair.local == local)
                    .unwrap_or_else(|| {
                        pairs.push(Pair { local, held: None });
                        pairs.len() - 1
                    });
                // NUL cannot occur in a parsed node name.
                *expr = Expr::voltage(format!("\0{i}"));
            } else {
                replace_pairs(left, program, pairs);
                replace_pairs(right, program, pairs);
            }
        }
        Expr::Unary { operand, .. } | Expr::LookupTable { input: operand, .. } => {
            replace_pairs(operand, program, pairs)
        }
        Expr::Function { args, .. } => {
            for arg in args {
                replace_pairs(arg, program, pairs)
            }
        }
        _ => {}
    }
}
