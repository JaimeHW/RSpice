//! Which blocks of the executed design a run keeps the signals of, once the
//! plan's block rules have spoken, and the level patterns that keep them.
//!
//! The rules ([`rspice_simulation_contract::save_blocks`]) decide block by
//! block; the engine's save list names signals by pattern. The patterns
//! are found top down: a block kept along with everything inside it is one
//! `x1.**`; a block kept while something inside it is not keeps the nets
//! directly inside it, `x1.*`, and each block inside it decides for itself.
//! So a skipped block costs a pattern per kept block beside it, and a design
//! with no rule keeps the patterns the Depth choice alone gives.
//!
//! The blocks are the drawn ones, each an occurrence of a schematic. A
//! block whose master is a netlist (a model library's subcircuit) has no
//! drawing to name its nets from, so its nets are kept with the block
//! holding it only when that block is kept whole.

use std::ops::Range;

use rspice_simulation_contract::output_policy::SimulationSavePolicy;
use rspice_simulation_contract::save_blocks::{
    BlockAt, SaveBlockKeep, SaveBlockRule, keeps_block, rule_in_force,
};

use super::selection::{OccurrenceNets, occurrence_at, occurrences_inside_range};

/// What the rules decide for each of `occurrences`, in their order: whether
/// the run keeps its nets, and the rule that decided.
#[must_use]
pub fn kept_occurrences(
    policy: &SimulationSavePolicy,
    rules: &[SaveBlockRule],
    occurrences: &[OccurrenceNets],
) -> Vec<(bool, Option<SaveBlockKeep>)> {
    occurrences
        .iter()
        .map(|occurrence| {
            let path = occurrence.occurrence();
            let rule = if rules.is_empty() {
                None
            } else {
                let cells = ancestor_cells(occurrences, occurrence);
                rule_in_force(
                    rules,
                    BlockAt {
                        path,
                        cells: &cells,
                    },
                )
            };
            (keeps_block(policy, rule, path.depth()), rule)
        })
        .collect()
}

/// The cell of each instance on the path to `occurrence`, the first level
/// first, ending with its own.
fn ancestor_cells<'a>(
    occurrences: &'a [OccurrenceNets],
    occurrence: &'a OccurrenceNets,
) -> Vec<&'a str> {
    let mut cells = Vec::with_capacity(occurrence.occurrence().depth());
    let mut level = occurrence.occurrence().parent();
    while let Some(path) = level.filter(|path| !path.is_root()) {
        cells.push(occurrence_at(occurrences, &path).map_or("", |index| occurrences[index].cell()));
        level = path.parent();
    }
    cells.reverse();
    if !occurrence.occurrence().is_root() {
        cells.push(occurrence.cell());
    }
    cells
}

/// The level patterns of the nets a run keeps in `occurrences` under
/// `policy` and `rules`: `**` for everything, `*` for the top level's own
/// nets, `x1.**` for everything inside X1, `x1.*` for X1's own. `None` when
/// no rule reaches a block, so the Depth choice alone decides; an empty
/// list when nothing is kept.
#[must_use]
pub fn kept_level_patterns(
    policy: &SimulationSavePolicy,
    rules: &[SaveBlockRule],
    occurrences: &[OccurrenceNets],
) -> Option<Vec<String>> {
    let decided = kept_occurrences(policy, rules, occurrences);
    if decided.iter().all(|(_, rule)| rule.is_none()) {
        return None;
    }
    let children: Vec<Range<usize>> = (0..occurrences.len())
        .map(|index| occurrences_inside_range(occurrences, index))
        .collect();
    // Deeper occurrences come later, so walking back settles every child
    // before its parent.
    let mut whole = vec![false; occurrences.len()];
    for index in (0..occurrences.len()).rev() {
        whole[index] = decided[index].0 && children[index].clone().all(|child| whole[child]);
    }
    let mut patterns = Vec::new();
    if !occurrences.is_empty() {
        cover(occurrences, &decided, &whole, &children, 0, &mut patterns);
    }
    Some(patterns)
}

fn cover(
    occurrences: &[OccurrenceNets],
    decided: &[(bool, Option<SaveBlockKeep>)],
    whole: &[bool],
    children: &[Range<usize>],
    index: usize,
    patterns: &mut Vec<String>,
) {
    let scope = occurrences[index].scope();
    let pattern = |tail: &str| {
        if scope.is_empty() {
            tail.to_owned()
        } else {
            format!("{scope}.{tail}")
        }
    };
    if whole[index] {
        patterns.push(pattern("**"));
        return;
    }
    if decided[index].0 {
        patterns.push(pattern("*"));
    }
    for child in children[index].clone() {
        cover(occurrences, decided, whole, children, child, patterns);
    }
}

#[cfg(test)]
mod tests;
