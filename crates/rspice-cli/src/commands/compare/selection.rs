//! Signal identity and indexed probe selection for waveform comparison.
use super::{CompareArgs, CompareResult, WaveformData, strip_outer_call};
use crate::commands::export_table::{QuantityIndex, event_operand, quantity_identity};
use std::collections::{HashMap, HashSet};

struct VariableIndex<'a> {
    names: &'a [ParsedVariableName],
    /// The columns of each name: more than one where a Verilog-A module
    /// declares variables that differ only in case, `X1:gm` and `X1:GM`.
    columns: HashMap<&'a VariableKey, Vec<usize>>,
    aliases: Option<QuantityIndex<'a>>,
    requested: Vec<bool>,
}

impl<'a> VariableIndex<'a> {
    fn new(names: &'a [ParsedVariableName], include_aliases: bool) -> Self {
        let mut columns = HashMap::<_, Vec<usize>>::with_capacity(names.len());
        for (index, name) in names.iter().enumerate() {
            columns.entry(&name.key).or_default().push(index);
        }
        let aliases =
            include_aliases.then(|| QuantityIndex::new(names.iter().map(|n| n.identity.as_str())));
        Self {
            names,
            columns,
            aliases,
            requested: vec![false; names.len()],
        }
    }

    /// The column that holds what column `index` of `other` holds: the one
    /// spelled so first, else the one that matches in any case, where each
    /// file has only one.
    fn counterpart(&self, other: &VariableIndex<'_>, index: usize) -> Option<usize> {
        let name = &other.names[index];
        let columns = self.columns.get(&name.key)?;
        let spelled = |&column: &usize| self.names[column].identity == name.identity;
        if let Some(column) = columns.iter().copied().find(spelled) {
            return Some(column);
        }
        match columns.as_slice() {
            [only] if other.columns[&name.key].len() == 1 => Some(*only),
            _ => None,
        }
    }

    fn selected(&mut self, request: &str) -> Vec<usize> {
        let (part, base) = split_variable_name(request);
        let mut matches = self
            .aliases
            .as_ref()
            .expect("explicit selection")
            .matching(base);
        if part.is_some() {
            matches.retain(|&i| self.names[i].key.part == part);
        }
        for &index in &matches {
            self.requested[index] = true;
        }
        matches
    }
}

/// Keep the complete name and type contract but only store samples for
/// the scale and columns reachable by the selectors.
pub(super) fn retained(names: &[String], requests: &[String]) -> Option<Vec<bool>> {
    let parsed: Vec<_> = names.iter().map(|name| parse_variable_name(name)).collect();
    if parsed.iter().collect::<HashSet<_>>().len() != names.len() {
        return None;
    }
    let mut index = VariableIndex::new(&parsed, true);
    for name in requests {
        index.selected(name);
    }
    index.requested[0] = true;
    Some(index.requested)
}

/// The first of `reference`'s signals that `candidate` does not have.
pub(super) fn first_missing<'n>(candidate: &[String], reference: &'n [String]) -> Option<&'n str> {
    let parse = |names: &[String]| -> Vec<_> {
        names.iter().map(|name| parse_variable_name(name)).collect()
    };
    let (candidate, names) = (parse(candidate), parse(reference));
    let candidate = VariableIndex::new(&candidate, false);
    let names = VariableIndex::new(&names, false);
    (0..reference.len())
        .find(|&index| candidate.counterpart(&names, index).is_none())
        .map(|index| reference[index].as_str())
}

pub(super) fn pairs(
    result: &WaveformData,
    golden: &WaveformData,
    args: &CompareArgs,
    section: &str,
    comparison: &mut CompareResult,
) -> Vec<(usize, usize)> {
    let result_names: Vec<_> = result
        .variables
        .iter()
        .map(|name| parse_variable_name(name))
        .collect();
    let golden_names: Vec<_> = golden
        .variables
        .iter()
        .map(|name| parse_variable_name(name))
        .collect();
    let selected = !args.variables.is_empty();
    let mut result_index = VariableIndex::new(&result_names, selected);
    let mut golden_index = VariableIndex::new(&golden_names, selected);
    let mut pairs = if selected {
        explicit_variable_pairs(
            result,
            golden,
            args,
            section,
            comparison,
            &mut result_index,
            &mut golden_index,
        )
    } else {
        for (index, name) in golden.variables.iter().enumerate().skip(1) {
            if result_index.counterpart(&golden_index, index).is_none() {
                comparison.missing(name, true, args, section);
            }
        }
        // Preserve result order for deterministic mismatch previews.
        (0..result_names.len())
            .filter_map(|index| Some((index, golden_index.counterpart(&result_index, index)?)))
            .collect()
    };

    // Signal selection never discards the independent coordinate contract.
    if result_names[0].key != golden_names[0].key {
        comparison.problems.push(format!(
            "independent coordinates differ: '{}' versus '{}'",
            result.variables[0], golden.variables[0]
        ));
    } else if !pairs.contains(&(0, 0)) {
        pairs.insert(0, (0, 0));
    }
    // A shared coordinate does not verify any of the circuit's outputs.
    if !pairs.iter().any(|&(left, right)| left != 0 && right != 0) {
        comparison
            .problems
            .push("no dependent signals matched the requested comparison".into());
    }
    for (index, name) in result.variables.iter().enumerate().skip(1) {
        if (selected && !result_index.requested[index])
            || (!selected && golden_index.counterpart(&result_index, index).is_none())
        {
            comparison.coverage.excluded.add(name);
        }
    }
    if selected {
        // Record unselected, golden-only probes too, without counting a
        // shared excluded probe twice.
        for (index, name) in golden.variables.iter().enumerate().skip(1) {
            if !golden_index.requested[index]
                && result_index.counterpart(&golden_index, index).is_none()
            {
                comparison.coverage.excluded.add(name);
            }
        }
    }
    pairs
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum ComplexPart {
    Real,
    Imag,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct VariableKey {
    part: Option<ComplexPart>,
    base: String,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct ParsedVariableName {
    /// The name in any case.
    pub(super) key: VariableKey,
    /// What tells it from another column of that name.
    identity: String,
}

pub(super) fn variable_name_matches(left: &str, right: &str) -> bool {
    parse_variable_name(left).key == parse_variable_name(right).key
}

pub(super) fn parse_variable_name(name: &str) -> ParsedVariableName {
    let (part, base) = split_variable_name(name);
    let identity = quantity_identity(base);
    let base = match event_operand(base) {
        Some(_) => identity.clone(),
        None => identity.to_ascii_lowercase(),
    };
    ParsedVariableName {
        key: VariableKey { part, base },
        identity,
    }
}

fn split_variable_name(name: &str) -> (Option<ComplexPart>, &str) {
    let trimmed = name.trim();
    if let Some(inner) = strip_outer_call(trimmed, "Re") {
        (Some(ComplexPart::Real), inner)
    } else if let Some(inner) = strip_outer_call(trimmed, "Im") {
        (Some(ComplexPart::Imag), inner)
    } else {
        (None, trimmed)
    }
}

fn explicit_variable_pairs(
    result: &WaveformData,
    golden: &WaveformData,
    args: &CompareArgs,
    section: &str,
    cmp_result: &mut CompareResult,
    result_index: &mut VariableIndex<'_>,
    golden_index: &mut VariableIndex<'_>,
) -> Vec<(usize, usize)> {
    let mut pairs = Vec::new();
    let mut seen = HashSet::new();

    for requested in &args.variables {
        let result_indices = result_index.selected(requested);
        let golden_indices = golden_index.selected(requested);

        {
            let meanings: HashSet<_> = result_indices
                .iter()
                .map(|&index| &result_index.names[index].key.base)
                .chain(
                    golden_indices
                        .iter()
                        .map(|&index| &golden_index.names[index].key.base),
                )
                .collect();
            if meanings.len() > 1 {
                cmp_result.problems.push(format!(
                    "variable selector '{requested}' is ambiguous; use a quantity-qualified name such as V({requested}) or I({requested})"
                ));
                continue;
            }
        }

        if result_indices.is_empty() || golden_indices.is_empty() {
            if result_indices.is_empty() {
                cmp_result.missing(requested, true, args, section);
            }
            if golden_indices.is_empty() {
                cmp_result.missing(requested, false, args, section);
            }
            continue;
        }

        let mut matched_golden = HashSet::new();

        for column in result_indices {
            let counterpart = golden_index
                .counterpart(result_index, column)
                .filter(|golden| golden_indices.contains(golden));
            let Some(golden) = counterpart else {
                cmp_result.missing(&result.variables[column], false, args, section);
                continue;
            };
            matched_golden.insert(golden);
            if seen.insert((column, golden)) {
                pairs.push((column, golden));
            }
        }

        for column in golden_indices {
            if !matched_golden.contains(&column) {
                cmp_result.missing(&golden.variables[column], true, args, section);
            }
        }
    }

    pairs
}
