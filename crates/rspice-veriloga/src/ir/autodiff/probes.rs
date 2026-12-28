//! Determine where a frequency-domain measurement can lose the effect
//! of a dynamic operator under a direct derivative of the same column.

use super::*;

#[derive(Default, Clone, Copy, PartialEq)]
struct Paths {
    direct: AxisMask,
    dynamic: AxisMask,
    // Number of independent gains since a solver direction or its last cut.
    // Two suffice to distinguish a*(b*V) from (a*b)*V.
    gains: u8,
}

impl Paths {
    fn include(&mut self, other: Self) {
        self.direct |= other.direct;
        self.dynamic |= other.dynamic;
        self.gains = self.gains.max(other.gains);
    }
}

struct Analysis<'a, const NOISE: bool> {
    arena: &'a ExprArena,
    families: &'a HashMap<SmolStr, SmolStr>,
    num_nodes: usize,
    paths: HashMap<SmolStr, Paths>,
    mixed: bool,
    dynamic_ddx: bool,
    scaled_input: bool,
    pending: Vec<(NodeId, Option<Paths>)>,
}

impl<const NOISE: bool> Analysis<'_, NOISE> {
    fn read(&self, name: &SmolStr) -> Paths {
        self.paths
            .get(self.families.get(name).unwrap_or(name))
            .copied()
            .unwrap_or_default()
    }

    /// Evaluate postorder without recursing on long sums and selector chains.
    fn expression(&mut self, root: NodeId) -> Paths {
        let arena = self.arena;
        let mut paths = Paths::default();
        self.pending.push((root, None));
        while let Some((id, outer)) = self.pending.pop() {
            let node = arena.node(id);
            if let Some(outer) = outer {
                // The chain rule adds the paths through a product or quotient.
                // Two alternative arms, on the other hand, never add directly.
                if !matches!(node, Node::Conditional(..)) {
                    self.mixed |= paths.direct & paths.dynamic != 0;
                }
                if matches!(node, Node::Ddx { .. }) && paths.dynamic != 0 {
                    self.dynamic_ddx = true;
                }
                if node.is_ac_cut() {
                    self.scaled_input |= paths.gains >= 2;
                    paths.dynamic |= paths.direct;
                    paths.direct = 0;
                    paths.gains = 0;
                } else if (paths.direct | paths.dynamic) != 0
                    && matches!(node, Node::Binary(BinaryOp::Mul | BinaryOp::Div, ..))
                {
                    paths.gains = (paths.gains + 1).min(2);
                    // Static source gains are also measured in a separate
                    // program; retain the position of the unit noise seed.
                    self.scaled_input |= (NOISE || paths.dynamic != 0) && paths.gains >= 2;
                }
                paths.include(outer);
                continue;
            }
            match *node {
                Node::Voltage(..) | Node::BranchCurrent(_) if NOISE => {}
                Node::Heavy(_, payload)
                    if NOISE
                        && let Heavy::WhiteNoise { site, .. }
                        | Heavy::FlickerNoise { site, .. }
                        | Heavy::NoiseTable { site, .. } = arena.heavy(payload) =>
                {
                    paths.direct |= node_bit(site.ordinal as usize);
                }
                Node::Voltage(pos, neg) => {
                    paths.direct |= node_bit(unpack_index(pos)) | node_bit(unpack_index(neg));
                }
                Node::BranchCurrent(i) => {
                    paths.direct |= axis_bit(
                        &DerivativeWrt::BranchCurrent(unpack_index(i)),
                        self.num_nodes,
                    );
                }
                Node::Var(name) => paths.include(self.read(arena.name(name))),
                Node::VarIndexed { payload, .. } => {
                    paths.include(self.read(arena.name(arena.indexed(payload).array)));
                }
                Node::FreezeDerivative(_) | Node::VarPackedIndexed { .. } | Node::Const(_) => {}
                _ => {
                    self.pending.push((id, Some(std::mem::take(&mut paths))));
                    if let Node::Conditional(_, yes, no) = *node {
                        self.pending.extend([(yes, None), (no, None)]);
                    } else {
                        crate::ir::arena::for_each_child(arena, node, &mut |arg| {
                            self.pending.push((arg, None));
                        });
                    }
                }
            }
        }
        paths
    }

    fn statements(
        &mut self,
        items: &[IrAssignmentItem],
        variables: &[VarDef],
        control: &dyn PipelineControl,
    ) -> Result<bool, PipelineCancelled> {
        let mut changed = false;
        for item in items {
            code_generation_checkpoint(control)?;
            match item {
                IrAssignmentItem::Assign(assignment) => {
                    let paths = self.expression(assignment.expr);
                    if paths != Paths::default() {
                        let name = &variables[assignment.var_index].name;
                        let stored = self
                            .paths
                            .entry(self.families.get(name).unwrap_or(name).clone())
                            .or_default();
                        let old = *stored;
                        stored.include(paths);
                        changed |= *stored != old;
                    }
                }
                IrAssignmentItem::Loop { body, .. } => {
                    while self.statements(body, variables, control)? {
                        changed = true;
                    }
                }
                _ => {}
            }
        }
        Ok(changed)
    }
}

/// Isolate only if direct and dynamic terms can add in one column.
/// The second flag identifies products of tangents from a differentiated
/// dynamic readback. Those need independent product measurements.
/// The third identifies stacked gains that may need rescaling before,
/// between or after operators. Keep pre-rounded scalar gains intact.
pub(super) fn classify<const NOISE: bool>(
    ir: &DeviceIR,
    contributions: &[NodeId],
    equation_of: &[usize],
    families: &HashMap<SmolStr, SmolStr>,
    num_nodes: usize,
    control: &dyn PipelineControl,
) -> Result<(bool, bool, bool), PipelineCancelled> {
    let arena = &ir.exprs;
    if !arena.has_ac_cut() && !NOISE {
        return Ok((false, false, false));
    }
    let mut analysis = Analysis::<NOISE> {
        arena,
        families,
        num_nodes,
        paths: HashMap::new(),
        mixed: false,
        dynamic_ddx: false,
        scaled_input: false,
        pending: Vec::new(),
    };
    analysis.statements(&ir.assignments, &ir.variables, control)?;
    let scalable = !arena.has_ddx();
    let mut sum = Paths::default();
    for (index, &expr) in contributions.iter().enumerate() {
        code_generation_checkpoint(control)?;
        // Multiple statements for one branch are added before its stamp.
        // Noise and ac_stim keep an independent gain per statement.
        if NOISE || (index > 0 && equation_of.get(index) != equation_of.get(index - 1)) {
            sum = Paths::default();
        }
        sum.include(analysis.expression(expr));
        analysis.mixed |= sum.direct & sum.dynamic != 0;
        // Sources use one probe for both cases. Physical directions
        // distinguish isolation from a rescalable low part.
        let done = if NOISE {
            analysis.mixed || (scalable && analysis.scaled_input)
        } else {
            analysis.dynamic_ddx || (analysis.mixed && scalable && analysis.scaled_input)
        };
        if done {
            break;
        }
    }
    Ok((
        analysis.mixed,
        analysis.dynamic_ddx,
        scalable && analysis.scaled_input,
    ))
}
