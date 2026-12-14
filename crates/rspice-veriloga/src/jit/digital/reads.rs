//! Which reads of a function can find their value undefined.
//!
//! The interpreter keeps a value only for the activation that computed it:
//! a `Wait` resumes into an empty table, a task enable returns into one, and
//! reading a value the running activation never computed is
//! [`DigitalEvalError::UndefinedValue`](crate::canonical_ir::digital_eval::DigitalEvalError).
//! A compiled frame's cells keep whatever was last stored in them, so the
//! compiled path has to know where that can happen.
//!
//! A read is safe when its definition dominates it in the activation graph:
//! the function's blocks with their `Jump` and `Branch` edges, under a root
//! whose edges go to every block an activation can begin in — the entry, and
//! every block a suspension resumes into. A definition earlier in the same
//! block is safe too, since a block runs from its start (an analog read
//! resumes mid-block with every value still to be read restored).
//!
//! Every other read is checked when it runs. A front end that routes what it
//! keeps across a suspension through block parameters, as RSpice's does,
//! produces none, so a sound plan pays nothing.

use crate::canonical_ir::cfg::{CfgFunction, CfgTerminator, DigitalWait};
use crate::canonical_ir::ids::{BlockId, ValueId};

const NONE: u32 = u32::MAX;

/// Where each value is defined, and the activation graph's dominator tree.
pub(crate) struct Reads {
    /// The defining block of each value; [`NONE`] for constants and leaves.
    block: Vec<u32>,
    /// The position in it: `0` for a parameter, `1 + i` for instruction `i`.
    position: Vec<u32>,
    /// Pre- and post-order numbers in the dominator tree; [`NONE`] for a
    /// block no activation reaches.
    pre: Vec<u32>,
    post: Vec<u32>,
}

impl Reads {
    pub(crate) fn of(function: &CfgFunction) -> Self {
        let values = function.values.len();
        let mut block = vec![NONE; values];
        let mut position = vec![0; values];
        for (index, cfg) in function.blocks.iter().enumerate() {
            for param in &cfg.params {
                block[usize::from(*param)] = index as u32;
            }
            for (at, instruction) in cfg.instructions.iter().enumerate() {
                block[usize::from(instruction.result)] = index as u32;
                position[usize::from(instruction.result)] = 1 + at as u32;
            }
        }
        let (pre, post) = dominator_tree(function);
        Self {
            block,
            position,
            pre,
            post,
        }
    }

    /// Whether reading `value` in `block`, before its instruction
    /// `instruction` (its terminator is `instructions.len()`), always finds
    /// it defined.
    pub(crate) fn safe(&self, value: ValueId, block: BlockId, instruction: usize) -> bool {
        let defined_in = self.block[usize::from(value)];
        if defined_in == NONE {
            // A constant or a leaf: never in the table, read as itself.
            return true;
        }
        let used_in = usize::from(block);
        if self.pre[used_in] == NONE {
            // No activation runs this block.
            return true;
        }
        if defined_in as usize == used_in {
            return self.position[usize::from(value)] <= instruction as u32;
        }
        let defined_in = defined_in as usize;
        self.pre[defined_in] != NONE
            && self.pre[defined_in] <= self.pre[used_in]
            && self.post[used_in] <= self.post[defined_in]
    }
}

/// The blocks an activation can begin in: the entry, and every block a
/// suspension resumes into.
fn activation_starts(function: &CfgFunction) -> Vec<usize> {
    let mut starts = vec![usize::from(function.entry)];
    for block in &function.blocks {
        if let CfgTerminator::Wait { wait, resume, .. } = &block.terminator {
            starts.push(usize::from(*resume));
            if let DigitalWait::Fork { branches } = wait {
                starts.extend(branches.iter().map(|branch| usize::from(*branch)));
            }
        }
    }
    starts
}

/// The edges an activation follows without suspending.
fn activation_successors(function: &CfgFunction, block: usize) -> Vec<usize> {
    let block = &function.blocks[block];
    match &block.terminator {
        CfgTerminator::Jump { .. } | CfgTerminator::Branch { .. } => {
            block.successors().into_iter().map(usize::from).collect()
        }
        // A repeat whose count is zero goes straight on, in the same
        // activation. The resume block is an activation start as well, so
        // the edge changes no dominator; it is here for completeness.
        CfgTerminator::Wait {
            wait: DigitalWait::Repeat { .. },
            resume,
            ..
        } => vec![usize::from(*resume)],
        _ => Vec::new(),
    }
}

/// The dominator tree of the activation graph (Cooper, Harvey and Kennedy,
/// "A Simple, Fast Dominance Algorithm"), as pre- and post-order numbers of
/// each block; [`NONE`] for an unreachable one.
fn dominator_tree(function: &CfgFunction) -> (Vec<u32>, Vec<u32>) {
    let count = function.blocks.len();
    let root = count;
    let mut successors: Vec<Vec<usize>> = (0..count)
        .map(|block| activation_successors(function, block))
        .collect();
    let mut starts = activation_starts(function);
    starts.sort_unstable();
    starts.dedup();
    successors.push(starts);

    // Reverse postorder from the root.
    let mut order = Vec::with_capacity(count + 1);
    let mut visited = vec![false; count + 1];
    let mut stack = vec![(root, 0usize)];
    visited[root] = true;
    while let Some((node, next)) = stack.pop() {
        if let Some(&successor) = successors[node].get(next) {
            stack.push((node, next + 1));
            if !visited[successor] {
                visited[successor] = true;
                stack.push((successor, 0));
            }
        } else {
            order.push(node);
        }
    }
    order.reverse();
    let mut rank = vec![NONE; count + 1];
    for (index, node) in order.iter().enumerate() {
        rank[*node] = index as u32;
    }
    let mut predecessors = vec![Vec::new(); count + 1];
    for (node, targets) in successors.iter().enumerate() {
        if rank[node] == NONE {
            continue;
        }
        for target in targets {
            predecessors[*target].push(node);
        }
    }

    let mut idom = vec![NONE as usize; count + 1];
    idom[root] = root;
    let mut changed = true;
    while changed {
        changed = false;
        for &node in order.iter().skip(1) {
            let mut new = NONE as usize;
            for &predecessor in &predecessors[node] {
                if idom[predecessor] == NONE as usize {
                    continue;
                }
                new = if new == NONE as usize {
                    predecessor
                } else {
                    intersect(&idom, &rank, predecessor, new)
                };
            }
            if new != idom[node] {
                idom[node] = new;
                changed = true;
            }
        }
    }

    let mut children = vec![Vec::new(); count + 1];
    for &node in order.iter().skip(1) {
        children[idom[node]].push(node);
    }
    let mut pre = vec![NONE; count + 1];
    let mut post = vec![NONE; count + 1];
    let (mut pre_clock, mut post_clock) = (0u32, 0u32);
    let mut stack = vec![(root, 0usize)];
    pre[root] = pre_clock;
    pre_clock += 1;
    while let Some((node, next)) = stack.pop() {
        if let Some(&child) = children[node].get(next) {
            stack.push((node, next + 1));
            pre[child] = pre_clock;
            pre_clock += 1;
            stack.push((child, 0));
        } else {
            post[node] = post_clock;
            post_clock += 1;
        }
    }
    pre.truncate(count);
    post.truncate(count);
    (pre, post)
}

fn intersect(idom: &[usize], rank: &[u32], mut a: usize, mut b: usize) -> usize {
    while a != b {
        while rank[a] > rank[b] {
            a = idom[a];
        }
        while rank[b] > rank[a] {
            b = idom[b];
        }
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canonical_ir::cfg::{
        CfgBlock, CfgInstruction, CfgValue, CfgValueKind, CfgValueType,
    };

    fn function(blocks: Vec<CfgBlock>, values: usize) -> CfgFunction {
        CfgFunction {
            entry: BlockId::from(0usize),
            blocks,
            values: (0..values)
                .map(|index| CfgValue {
                    id: ValueId::from(index),
                    value_type: CfgValueType::Integer,
                    kind: CfgValueKind::BlockParameter,
                })
                .collect(),
            shapes: Vec::new(),
        }
    }

    fn block(
        id: usize,
        params: Vec<usize>,
        results: Vec<usize>,
        terminator: CfgTerminator,
    ) -> CfgBlock {
        CfgBlock {
            id: BlockId::from(id),
            params: params.into_iter().map(ValueId::from).collect(),
            instructions: results
                .into_iter()
                .map(|result| CfgInstruction {
                    result: ValueId::from(result),
                })
                .collect(),
            terminator,
        }
    }

    /// A diamond: what the entry computes is safe in both arms and at the
    /// join; what one arm computes is safe in neither the other nor the join.
    #[test]
    fn a_definition_is_safe_exactly_where_it_dominates() {
        let jump = |target: usize| CfgTerminator::Jump {
            target: BlockId::from(target),
            args: Vec::new(),
        };
        let f = function(
            vec![
                block(
                    0,
                    vec![],
                    vec![0],
                    CfgTerminator::Branch {
                        condition: ValueId::from(0usize),
                        then_target: BlockId::from(1usize),
                        then_args: Vec::new(),
                        else_target: BlockId::from(2usize),
                        else_args: Vec::new(),
                    },
                ),
                block(1, vec![], vec![1], jump(3)),
                block(2, vec![], vec![2], jump(3)),
                block(3, vec![], vec![], CfgTerminator::Return),
            ],
            3,
        );
        let reads = Reads::of(&f);
        let (v0, v1) = (ValueId::from(0usize), ValueId::from(1usize));
        assert!(reads.safe(v0, BlockId::from(1usize), 0));
        assert!(reads.safe(v0, BlockId::from(3usize), 0));
        assert!(reads.safe(v1, BlockId::from(1usize), 1));
        assert!(!reads.safe(v1, BlockId::from(1usize), 0));
        assert!(!reads.safe(v1, BlockId::from(2usize), 0));
        assert!(!reads.safe(v1, BlockId::from(3usize), 0));
    }

    /// A suspension starts a new activation: nothing computed before it is
    /// safe after it, even on the only path there.
    #[test]
    fn nothing_crosses_a_suspension() {
        let f = function(
            vec![
                block(
                    0,
                    vec![],
                    vec![0],
                    CfgTerminator::Wait {
                        wait: DigitalWait::Event(Vec::new()),
                        resume: BlockId::from(1usize),
                        resume_args: vec![ValueId::from(0usize)],
                    },
                ),
                block(1, vec![1], vec![], CfgTerminator::Return),
            ],
            2,
        );
        let reads = Reads::of(&f);
        assert!(!reads.safe(ValueId::from(0usize), BlockId::from(1usize), 0));
        assert!(reads.safe(ValueId::from(1usize), BlockId::from(1usize), 0));
        assert!(reads.safe(ValueId::from(0usize), BlockId::from(0usize), 1));
    }
}
