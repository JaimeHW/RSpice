//! Which nodes of a compiled Verilog-A module's instance its DC equations tie
//! together, read from the compiled module for the DC ground-path walk.
//!
//! The walk cannot see inside a module, so every component a module terminal
//! reaches used to stay uncertain: a node only a module's capacitor or its
//! controlled current reaches could not be proven to have no DC path, and the
//! operating point held every node through the floor instead of that one.

use rspice_veriloga::CompiledModel;
use rspice_veriloga::codegen::{BytecodeProgram, CompiledBranchSource, Instruction, StampIndex};

use crate::netlist::{Element, ModuleDcConduction};

/// The DC conduction `model` gives an instance card with `node_count` nodes;
/// `None` when the compiled module does not say.
///
/// A module's nodes are its terminals, its internal nodes and ground. Each
/// contribution ties nodes as the walk ties a deck element's:
///
/// - A potential contribution, an indirect one or one that reads a branch
///   current, and every source branch, conducts like a voltage source: it
///   ties every node it names.
/// - A current contribution whose DC derivatives name a voltage of its own
///   branch conducts, and ties its branch to every node its value reads. A
///   derivative that is a `ddt()` operand's alone vanishes at DC
///   ([`vanishes_at_dc`]) and names nothing.
/// - Any other current contribution is a controlled current, open between
///   its terminals as a VCCS's output is, and its sense nodes draw nothing;
///   a contribution whose only derivatives vanish at DC carries nothing
///   there, as a capacitor does.
///
/// A digital module with no analog equations ties nothing: its ports reach
/// the analog side only through the converters the build inserts.
///
/// Filters and switch branches keep their own states, which these rules do
/// not read, so a module with any is not answered.
pub(super) fn module_dc_conduction(
    model: &CompiledModel,
    has_digital_content: bool,
    node_count: usize,
) -> Option<ModuleDcConduction> {
    if keeps_own_equations(model) {
        return None;
    }
    let analog = !model.stamp_programs.is_empty() || !model.branch_sources.is_empty();
    if has_digital_content {
        // A digital port can span several card nodes, which the terminal
        // numbering below does not map.
        return (!analog).then(ModuleDcConduction::default);
    }
    let terminals = model.num_terminals;
    if node_count != terminals {
        return None;
    }
    let mut nodes = ModuleNodes::of(model);
    for source in &model.branch_sources {
        nodes.tie_branch(source)?;
    }
    for program in &model.stamp_programs {
        // A location's column is the right-hand side's placeholder; its row
        // is an end of the contribution's branch.
        let branch: Vec<&StampIndex> = program
            .stamp_locations
            .iter()
            .map(|location| &location.row)
            .collect();
        let dc_jacobian: Vec<_> = program
            .jacobian_programs
            .iter()
            .filter(|entry| !vanishes_at_dc(&entry.program))
            .collect();
        let jacobian: Vec<&StampIndex> = dc_jacobian
            .iter()
            .flat_map(|entry| [&entry.row, &entry.col])
            .collect();
        let reads_branch = branch
            .iter()
            .chain(&jacobian)
            .any(|node| matches!(node, StampIndex::Branch(_)));
        let named: Vec<usize> = branch
            .iter()
            .chain(&jacobian)
            .filter_map(|node| nodes.index(node))
            .collect();
        if program.branch_ordinal.is_some() || program.indirect || reads_branch {
            nodes.tie(&named);
            continue;
        }
        let ends: Vec<usize> = branch.iter().filter_map(|node| nodes.index(node)).collect();
        let conducts = dc_jacobian
            .iter()
            .filter_map(|entry| nodes.index(&entry.col))
            .any(|column| ends.contains(&column));
        if conducts {
            nodes.tie(&named);
        }
    }
    let mut conduction = nodes.terminal_sets();
    conduction.tied.retain(|set| set.len() > 1);
    Some(conduction)
}

/// The terminals the currents of `model` connect at any time, as sets of
/// terminal positions, one by itself where none does; `None` when the
/// compiled module does not say.
///
/// A contribution carries its current between the two ends of its branch and
/// nowhere else, whatever its value reads, so a node it only senses is not
/// connected by it. A filter and a switch branch keep equations of their own,
/// which this does not read.
pub(super) fn module_current_links(model: &CompiledModel) -> Option<ModuleDcConduction> {
    if keeps_own_equations(model) {
        return None;
    }
    let mut nodes = ModuleNodes::of(model);
    for source in &model.branch_sources {
        nodes.tie_branch(source)?;
    }
    for program in &model.stamp_programs {
        let ends: Vec<usize> = program
            .stamp_locations
            .iter()
            .map(|location| &location.row)
            .chain(program.jacobian_programs.iter().map(|entry| &entry.row))
            .filter_map(|row| nodes.index(row))
            .collect();
        nodes.tie(&ends);
    }
    Some(nodes.terminal_sets())
}

/// Whether a module has a filter or a switch branch, whose states its
/// contributions do not show.
fn keeps_own_equations(model: &CompiledModel) -> bool {
    !model.laplace_filters.is_empty()
        || !model.zi_filters.is_empty()
        || !model.switch_branch_variables.is_empty()
}

/// A module's nodes, its terminals, then its internal nodes, then ground,
/// and which of them are tied together.
struct ModuleNodes {
    terminals: usize,
    internal: usize,
    parent: Vec<usize>,
}

impl ModuleNodes {
    fn of(model: &CompiledModel) -> Self {
        let ground = model.num_terminals + model.internal_nodes;
        Self {
            terminals: model.num_terminals,
            internal: model.internal_nodes,
            parent: (0..=ground).collect(),
        }
    }

    /// `None` for a branch current, which is no node.
    fn index(&self, node: &StampIndex) -> Option<usize> {
        match node {
            StampIndex::Terminal(terminal) => (*terminal < self.terminals).then_some(*terminal),
            StampIndex::Internal(internal) => {
                (*internal < self.internal).then_some(self.terminals + internal)
            }
            StampIndex::Ground => Some(self.terminals + self.internal),
            StampIndex::Branch(_) => None,
        }
    }

    fn root(&mut self, mut node: usize) -> usize {
        while self.parent[node] != node {
            self.parent[node] = self.parent[self.parent[node]];
            node = self.parent[node];
        }
        node
    }

    fn tie(&mut self, nodes: &[usize]) {
        if let Some((&first, rest)) = nodes.split_first() {
            for &node in rest {
                let (left, right) = (self.root(first), self.root(node));
                self.parent[right] = left;
            }
        }
    }

    /// Tie the ends of a source branch, or `None` when they are not nodes.
    fn tie_branch(&mut self, source: &CompiledBranchSource) -> Option<()> {
        let ends = [self.index(&source.pos)?, self.index(&source.neg)?];
        self.tie(&ends);
        Some(())
    }

    fn terminal_sets(mut self) -> ModuleDcConduction {
        let ground = self.terminals + self.internal;
        let mut members: Vec<Vec<usize>> = vec![Vec::new(); ground + 1];
        for terminal in 0..self.terminals {
            let root = self.root(terminal);
            members[root].push(terminal);
        }
        let ground_root = self.root(ground);
        let grounded = std::mem::take(&mut members[ground_root]);
        ModuleDcConduction {
            tied: members.into_iter().filter(|set| !set.is_empty()).collect(),
            grounded,
        }
    }
}

/// Whether a derivative program is zero at DC whatever its operands: a
/// `ddt()` value or derivative, a zero constant, or sums, products, quotients
/// and negations that keep one. Any other instruction, a jump among them,
/// is taken to be nonzero.
fn vanishes_at_dc(program: &BytecodeProgram) -> bool {
    let mut stack: Vec<bool> = Vec::new();
    for instruction in &program.instructions {
        let vanishes = match instruction {
            Instruction::PushConst(value) => *value == 0.0,
            Instruction::PushParam(_)
            | Instruction::PushParamGiven(_)
            | Instruction::PushVoltage(..)
            | Instruction::PushInternalVoltage(_)
            | Instruction::PushVariable(_)
            | Instruction::PushTemperature
            | Instruction::PushVt
            | Instruction::PushMfactor => false,
            Instruction::Neg => match stack.pop() {
                Some(operand) => operand,
                None => return false,
            },
            Instruction::DdtState(_) => {
                if stack.pop().is_none() {
                    return false;
                }
                true
            }
            Instruction::Add
            | Instruction::Sub
            | Instruction::Mul
            | Instruction::Div
            | Instruction::DdtDerivativeState(_) => {
                let (Some(right), Some(left)) = (stack.pop(), stack.pop()) else {
                    return false;
                };
                match instruction {
                    Instruction::Add | Instruction::Sub => left && right,
                    Instruction::Mul => left || right,
                    Instruction::Div => left,
                    _ => true,
                }
            }
            _ => return false,
        };
        stack.push(vanishes);
    }
    stack.len() == 1 && stack[0]
}

/// [`module_dc_conduction`] for an instance card of a cached module.
pub(super) fn cached_module_dc_conduction(
    entry: &super::veriloga_cache::CachedVerilogAModel,
    element: &Element,
) -> Option<ModuleDcConduction> {
    let has_digital_content = entry
        .canonical_ir
        .as_deref()
        .is_some_and(|artifact| artifact.digital.has_executable_content());
    module_dc_conduction(&entry.model, has_digital_content, element.nodes.len())
}
