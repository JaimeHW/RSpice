//! The analog operators with state a module's noise depends on.
//!
//! A noise measurement holds every operator with state at its operating-point
//! value: a `ddt` at zero, an `idt` at its initial condition. A noise process
//! measured while the circuit moves (over a periodic orbit, or during a
//! transient) has to see what such an operator really delivers there, and an
//! analysis can only supply the operators it knows the noise reads. This pass
//! names them, and how each enters.

use std::collections::{BTreeMap, HashMap};

use super::cfg::{CfgBinaryOp, CfgBlock, CfgFunction, CfgTerminator, CfgUnaryOp, CfgValueKind};
use super::state::CanonicalStateOperator;
use super::{BlockId, CfgModel, ExprId, ValueId};

/// Operator sites, each by the expression the body names it by.
pub(crate) type Sites = BTreeMap<ExprId, CanonicalStateOperator>;

/// The operator sites a module's noise depends on, by how it does.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct NoiseOperators {
    /// Sites whose output decides whether a process is active, its power, its
    /// exponent or its table.
    pub(crate) power: Sites,
    /// Sites whose output a process's gain into an equation reads.
    pub(crate) gain: Sites,
    /// Sites a process reaches an equation through: it is part of their input.
    pub(crate) routing: Sites,
    /// Sites whose output reaches an equation of the module, whatever the
    /// noise does with it.
    pub(crate) equations: Sites,
    /// Whether a process's power or gain reads something that can change while
    /// every node of the circuit stands still.
    pub(crate) moves: bool,
}

impl NoiseOperators {
    /// The operators with state the noise of `cfg` depends on.
    ///
    /// A condition counts where it chooses a value the noise reads, and not
    /// where it only guards something else. A body whose equations or noise
    /// read a branch's current as storage counts as reading every site: the
    /// current's dependencies are not in the graph.
    pub(crate) fn of(cfg: &CfgModel) -> Self {
        let function = &cfg.function;
        if cfg.noise_processes.is_empty() && cfg.noise.is_empty() {
            return Self::default();
        }
        let mut power = Vec::new();
        // A source's power carries the square of its gain and a process's does
        // not, so the sources stand in only where no process was built.
        if cfg.noise_processes.is_empty() {
            for source in &cfg.noise {
                power.extend([source.active, source.psd]);
                power.extend(source.exponent);
                power.extend(source.table.iter().copied());
            }
        }
        for process in &cfg.noise_processes {
            power.extend([process.active, process.psd]);
            power.extend(process.exponent);
            power.extend(process.table.iter().copied());
            if let Some(site) = &process.site {
                power.push(site.psd);
                power.extend(site.exponent);
            }
        }

        let flow = ValueFlow::new(function);
        let power = flow.reached(power);
        let equations = flow.reached(
            cfg.residuals
                .iter()
                .chain(cfg.activations.iter().flatten())
                .copied()
                .collect(),
        );
        if function.values.iter().any(|value| {
            let index = usize::from(value.id);
            (power[index] || equations[index])
                && matches!(
                    value.kind,
                    CfgValueKind::BranchFlow(_) | CfgValueKind::ContributedCurrent { .. }
                )
        }) {
            let every = sites(function, |_| true);
            return Self {
                power: every.clone(),
                gain: every.clone(),
                routing: every.clone(),
                equations: every,
                moves: true,
            };
        }

        let dependent = noise_dependencies(function);
        let depends = |value: ValueId| dependent[usize::from(value)];
        // An operating-point report the equations never read may carry noise
        // to nowhere.
        let carries = |value: ValueId| depends(value) && equations[usize::from(value)];
        let mut gain = Vec::new();
        for value in function.values.iter().filter(|value| carries(value.id)) {
            gain.extend(gain_operands(&value.kind, &depends));
            gain.extend(flow.choices(value.id));
        }
        for (&residual, activation) in cfg.residuals.iter().zip(&cfg.activations) {
            gain.extend(activation.filter(|_| depends(residual)));
        }
        let gain = flow.reached(gain);
        let moves = function.values.iter().any(|value| {
            let index = usize::from(value.id);
            (power[index] || gain[index]) && moves_at_fixed_bias(&value.kind)
        });
        Self {
            moves,
            power: sites(function, |value| power[usize::from(value)]),
            gain: sites(function, |value| gain[usize::from(value)]),
            routing: sites(function, carries),
            equations: sites(function, |value| equations[usize::from(value)]),
        }
    }

    /// The operators whose output a process's power or gain reads, by name.
    #[cfg(feature = "rust-codegen")]
    pub(crate) fn read(&self) -> std::collections::BTreeSet<&'static str> {
        self.power
            .values()
            .chain(self.gain.values())
            .map(|operator| operator.name())
            .collect()
    }
}

/// Whether the value of `kind` can change while its operands and every node of
/// the circuit stand still: the output of a filter, the time, or a variable an
/// event or a digital process sets.
fn moves_at_fixed_bias(kind: &CfgValueKind) -> bool {
    use CanonicalStateOperator as Operator;
    match kind {
        CfgValueKind::Time
        | CfgValueKind::EventState(_)
        | CfgValueKind::EvaluationInput(_)
        | CfgValueKind::EvaluationInputIndexed { .. }
        | CfgValueKind::DigitalAnalogVariable { .. } => true,
        kind => site(kind).is_some_and(|(_, operator)| {
            !matches!(operator, Operator::Ddt | Operator::Idt | Operator::IdtMod)
        }),
    }
}

/// The site of an operator whose output a waveform carries. A `$limit` or a
/// table lookup keeps a record too, but its output at a solved point is a
/// function of its operands there.
fn site(kind: &CfgValueKind) -> Option<(ExprId, CanonicalStateOperator)> {
    use CanonicalStateOperator as Operator;
    let super::cfg::CfgStateSite(operator, family) = kind.state_site()?;
    (!matches!(family, Operator::Limit | Operator::TableLookup)).then_some((operator, family))
}

/// The sites of the operators `counts` admits.
fn sites(function: &CfgFunction, counts: impl Fn(ValueId) -> bool) -> Sites {
    function
        .values
        .iter()
        .filter(|value| counts(value.id))
        .filter_map(|value| site(&value.kind))
        .collect()
}

/// The operands whose values the derivative of `kind` along a noise process
/// reads. A sum reads none of them, nor does a check that passes its right
/// operand on. A selection reads only its condition and a product the other
/// factor. Any other operation may read them all.
fn gain_operands(kind: &CfgValueKind, depends: &impl Fn(ValueId) -> bool) -> Vec<ValueId> {
    match kind {
        CfgValueKind::NoiseProcess(_)
        | CfgValueKind::BlockParameter
        | CfgValueKind::Unary {
            op: CfgUnaryOp::Neg,
            ..
        }
        | CfgValueKind::Binary {
            op:
                CfgBinaryOp::Add
                | CfgBinaryOp::Sub
                | CfgBinaryOp::CheckedValue
                | CfgBinaryOp::DiscreteValue,
            ..
        } => Vec::new(),
        CfgValueKind::Select { condition, .. } if !depends(*condition) => vec![*condition],
        CfgValueKind::SumProductsDiv { terms, divisor } if !depends(*divisor) => terms
            .iter()
            .flat_map(|&(left, right)| [(left, right), (right, left)])
            .filter(|&(factor, _)| depends(factor))
            .map(|(_, other)| other)
            .chain([*divisor])
            .collect(),
        CfgValueKind::Binary {
            op: CfgBinaryOp::Mul,
            left,
            right,
        } if depends(*left) != depends(*right) => {
            vec![if depends(*left) { *right } else { *left }]
        }
        CfgValueKind::Binary {
            op: CfgBinaryOp::Div,
            left,
            right,
        } if depends(*left) && !depends(*right) => vec![*right],
        kind if kind.state_site().is_some() => kind
            .operands()
            .into_iter()
            .filter(|&operand| !depends(operand))
            .collect(),
        kind => kind.operands(),
    }
}

/// How the values of a function reach one another: through their operands,
/// through the arguments a merge chooses among, and through the conditions it
/// chooses by.
struct ValueFlow<'a> {
    function: &'a CfgFunction,
    incoming: HashMap<ValueId, Vec<ValueId>>,
    /// The block each block parameter belongs to, and its place there.
    merges: HashMap<ValueId, (BlockId, usize)>,
    predecessors: Vec<Vec<BlockId>>,
    dominators: Vec<Option<BlockId>>,
}

/// Which arguments of one block parameter the paths leaving a block deliver.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Delivers {
    None,
    One(ValueId),
    Several,
}

impl Delivers {
    fn or(self, other: Self) -> Self {
        match (self, other) {
            (Self::None, other) | (other, Self::None) => other,
            (one, other) if one == other => one,
            _ => Self::Several,
        }
    }
}

impl<'a> ValueFlow<'a> {
    fn new(function: &'a CfgFunction) -> Self {
        let mut predecessors = vec![Vec::new(); function.blocks.len()];
        let mut merges = HashMap::new();
        for block in &function.blocks {
            for (target, _) in edges(block) {
                predecessors[usize::from(target)].push(block.id);
            }
            for (place, &parameter) in block.params.iter().enumerate() {
                merges.insert(parameter, (block.id, place));
            }
        }
        Self {
            function,
            incoming: super::charge::block_parameter_arguments(function),
            merges,
            predecessors,
            dominators: super::cfg_opt::dominators(&function.blocks, function.entry),
        }
    }

    /// Whether each value of the function reaches any of `roots`.
    fn reached(&self, roots: Vec<ValueId>) -> Vec<bool> {
        let mut seen = vec![false; self.function.values.len()];
        let mut pending = roots;
        while let Some(id) = pending.pop() {
            if std::mem::replace(&mut seen[usize::from(id)], true) {
                continue;
            }
            match &self.function.value(id).kind {
                CfgValueKind::BlockParameter => {
                    pending.extend(self.incoming.get(&id).into_iter().flatten().copied());
                    pending.extend(self.choices(id));
                }
                // The value is the right operand's; the left is only checked.
                CfgValueKind::Binary {
                    op: CfgBinaryOp::CheckedValue | CfgBinaryOp::DiscreteValue,
                    right,
                    ..
                } => pending.push(*right),
                kind => pending.extend(kind.operands()),
            }
        }
        seen
    }

    /// The conditions that choose which argument the block parameter `id`
    /// takes; none for any other value.
    ///
    /// The choice is made after the last block every path to the merge passes
    /// through, by a branch whose arms can deliver different arguments. A loop
    /// also chooses by how often it runs, so at the head of one every
    /// condition in its body counts.
    fn choices(&self, id: ValueId) -> Vec<ValueId> {
        let Some(&(merge, place)) = self.merges.get(&id) else {
            return Vec::new();
        };
        let dominator = self.dominators[usize::from(merge)];
        let mut delivers = HashMap::new();
        let mut region = Vec::new();
        let mut pending = self.predecessors[usize::from(merge)].clone();
        while let Some(block) = pending.pop() {
            if delivers.insert(block, Delivers::None).is_some() {
                continue;
            }
            region.push(block);
            if Some(block) != dominator {
                pending.extend(&self.predecessors[usize::from(block)]);
            }
        }
        let repeats = delivers.contains_key(&merge);
        let mut settled = repeats;
        while !settled {
            settled = true;
            for &block in &region {
                let now = edges(self.function.block(block))
                    .map(|(target, arguments)| {
                        if target == merge {
                            Delivers::One(arguments[place])
                        } else {
                            delivers.get(&target).copied().unwrap_or(Delivers::None)
                        }
                    })
                    .fold(Delivers::None, Delivers::or);
                settled &= delivers.insert(block, now) == Some(now);
            }
        }
        region
            .into_iter()
            .filter(|block| repeats || delivers[block] == Delivers::Several)
            .filter_map(|block| match self.function.block(block).terminator {
                CfgTerminator::Branch { condition, .. } => Some(condition),
                _ => None,
            })
            .collect()
    }
}

/// The edges out of `block`, each with the arguments it passes.
fn edges(block: &CfgBlock) -> impl Iterator<Item = (BlockId, &[ValueId])> {
    let edges = match &block.terminator {
        CfgTerminator::Jump { target, args } => [Some((*target, args.as_slice())), None],
        CfgTerminator::Branch {
            then_target,
            then_args,
            else_target,
            else_args,
            ..
        } => [
            Some((*then_target, then_args.as_slice())),
            Some((*else_target, else_args.as_slice())),
        ],
        CfgTerminator::Wait {
            resume,
            resume_args,
            ..
        } => [Some((*resume, resume_args.as_slice())), None],
        CfgTerminator::Return | CfgTerminator::Unset => [None, None],
    };
    edges.into_iter().flatten()
}

/// Track structural dependence on a stochastic realization through every CFG
/// operation, including comparisons and Boolean control. AD liveness is not
/// sufficient here: predicates are intentionally piecewise constant to AD,
/// but selecting a circuit equation from the random realization is still
/// nonlinear stochastic routing and must fail closed.
pub(crate) fn noise_dependencies(function: &CfgFunction) -> Vec<bool> {
    let mut users = vec![Vec::new(); function.values.len()];
    for value in &function.values {
        for operand in value.kind.operands() {
            users[usize::from(operand)].push(value.id);
        }
    }
    for block in &function.blocks {
        for (target, arguments) in edges(block) {
            let parameters = &function.block(target).params;
            for (&parameter, &argument) in parameters.iter().zip(arguments) {
                users[usize::from(argument)].push(parameter);
            }
        }
    }

    let mut dependent = vec![false; function.values.len()];
    let mut pending = Vec::new();
    for value in &function.values {
        if matches!(value.kind, CfgValueKind::NoiseProcess(_)) {
            dependent[usize::from(value.id)] = true;
            pending.push(value.id);
        }
    }
    while let Some(value) = pending.pop() {
        for &user in &users[usize::from(value)] {
            let index = usize::from(user);
            if !dependent[index] {
                dependent[index] = true;
                pending.push(user);
            }
        }
    }
    dependent
}

#[cfg(test)]
mod tests {
    use crate::{CompilerOptions, VerilogACompiler};

    /// The operators the noise of a two-terminal module with this analog body
    /// depends on: `[power, gain, routing]` by operator, in family order.
    fn operators(body: &str) -> Vec<(String, [bool; 3])> {
        let source = format!(
            "module noisy(p,n); inout p,n; electrical p,n; real x, y, z;
             analog begin {body} end endmodule"
        );
        VerilogACompiler::new(CompilerOptions::default())
            .compile_runtime(&source, None)
            .expect("compile the noisy module")
            .model
            .noise_operators
            .iter()
            .map(|site| {
                (
                    site.operator.to_string(),
                    [site.power, site.gain, site.routing],
                )
            })
            .collect()
    }

    /// An operator counts where a process's magnitude, its gain or its path
    /// runs through it, and not where its output is only added beside the
    /// noise or decides something the noise does not read.
    #[test]
    fn noise_names_the_operators_it_reads_and_how() {
        const POWER: [bool; 3] = [true, false, false];
        const GAIN: [bool; 3] = [false, true, false];
        const ROUTING: [bool; 3] = [false, false, true];
        let cases: [(&str, &[(&str, [bool; 3])]); 16] = [
            ("I(p,n) <+ ddt(V(p,n)) + white_noise(1.0);", &[]),
            ("I(p,n) <+ ddt(V(p,n));", &[]),
            (
                "y = ddt(V(p,n)); I(p,n) <+ y + white_noise(abs(y));",
                &[("ddt", POWER)],
            ),
            (
                "y = idt(V(p,n), 0.5); I(p,n) <+ flicker_noise(1.0, y);",
                &[("idt", POWER)],
            ),
            (
                "if (idtmod(V(p,n), 0.0, 1.0) > 0.5) y = 1.0; else y = 2.0;
                 I(p,n) <+ white_noise(y);",
                &[("idtmod", POWER)],
            ),
            (
                "y = ddt(V(p,n)); I(p,n) <+ -(y + 1.0) * white_noise(1.0);",
                &[("ddt", GAIN)],
            ),
            (
                "I(p,n) <+ white_noise(1.0) / (2.0 + idt(V(p,n), 0.0));",
                &[("idt", GAIN)],
            ),
            (
                "y = white_noise(1.0); I(p,n) <+ idt(V(p,n) + y, 0.0) + 2.0 * ddt(y);",
                &[("ddt", ROUTING), ("idt", ROUTING)],
            ),
            // A selection scales neither arm by the other terms beside it.
            (
                "x = ddt(V(p,n)); y = idt(V(p,n), 0.0);
                 I(p,n) <+ (y > 0.0) ? x + white_noise(1.0) : 0.0;",
                &[("idt", [true, true, false])],
            ),
            // Nor does the check a switch branch makes of what it retains.
            (
                "x = ddt(V(p,n));
                 if (V(p,n) > 0.0) V(p,n) <+ 0.0;
                 else begin
                     I(p,n) <+ x + white_noise(1.0);
                     I(p,n) <+ V(p,n);
                 end",
                &[],
            ),
            // A report the equations never read carries its noise nowhere.
            (
                "y = white_noise(1.0); z = y * idt(V(p,n), 0.0); I(p,n) <+ y;",
                &[],
            ),
            // A condition counts where it chooses what the noise reads.
            (
                "if (idtmod(V(p,n), 0.0, 1.0) > 0.5) I(p,n) <+ white_noise(1.0);",
                &[("idtmod", [true, true, false])],
            ),
            (
                "if (idtmod(V(p,n), 0.0, 1.0) > 0.5) y = 1.0; else y = 2.0;
                 I(p,n) <+ y * V(p,n) + white_noise(1.0);",
                &[],
            ),
            (
                "x = idt(V(p,n), 0.0); z = 0.0;
                 if (V(p,n) > 0.0) begin
                     if (x > 0.5) z = 1.0;
                     y = 1.0;
                 end else y = 2.0;
                 I(p,n) <+ z + white_noise(y);",
                &[],
            ),
            (
                "x = idt(V(p,n), 0.0); z = 0.0;
                 if (V(p,n) > 0.0) begin
                     if (x > 0.5) z = 1.0;
                     y = 1.0;
                 end else y = 2.0;
                 I(p,n) <+ y + white_noise(z);",
                &[("idt", POWER)],
            ),
            (
                "x = idt(V(p,n), 0.0); y = 1.0;
                 while (y < x) y = 2.0 * y;
                 I(p,n) <+ white_noise(y);",
                &[("idt", POWER)],
            ),
        ];
        for (body, expected) in cases {
            let expected: Vec<_> = expected
                .iter()
                .map(|&(operator, uses)| (operator.to_string(), uses))
                .collect();
            assert_eq!(operators(body), expected, "{body}");
        }
    }
}
