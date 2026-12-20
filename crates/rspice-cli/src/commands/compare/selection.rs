//! Signal identity and indexed probe selection for waveform comparison.
use super::{CompareArgs, CompareResult, WaveformData, strip_outer_call};
use crate::commands::export_table::{QuantityIndex, quantity_identity};
use std::collections::{HashMap, HashSet};

struct VariableIndex<'a> {
    names: &'a [ParsedVariableName],
    exact: HashMap<&'a VariableKey, usize>,
    aliases: Option<QuantityIndex<'a>>,
    requested: Vec<bool>,
}

impl<'a> VariableIndex<'a> {
    fn new(names: &'a [ParsedVariableName], include_aliases: bool) -> Self {
        let mut exact = HashMap::with_capacity(names.len());
        for (index, name) in names.iter().enumerate() {
            exact.insert(&name.key, index);
        }
        let aliases =
            include_aliases.then(|| QuantityIndex::new(names.iter().map(|n| n.key.base.as_str())));
        Self {
            names,
            exact,
            aliases,
            requested: vec![false; names.len()],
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
    let mut index = VariableIndex::new(&parsed, true);
    if index.exact.len() != names.len() {
        return None;
    }
    for name in requests {
        index.selected(name);
    }
    index.requested[0] = true;
    Some(index.requested)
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
        for (name, parsed) in golden.variables.iter().zip(&golden_names).skip(1) {
            if !result_index.exact.contains_key(&parsed.key) {
                comparison.missing(name, true, args, section);
            }
        }
        // Preserve result order for deterministic mismatch previews.
        result_names
            .iter()
            .enumerate()
            .filter_map(|(index, name)| {
                golden_index
                    .exact
                    .get(&name.key)
                    .map(|&golden| (index, golden))
            })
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
            || (!selected && !golden_index.exact.contains_key(&result_names[index].key))
        {
            comparison.coverage.excluded.add(name);
        }
    }
    if selected {
        // Record unselected, golden-only probes too, without counting a
        // shared excluded probe twice.
        for (index, name) in golden.variables.iter().enumerate().skip(1) {
            if !golden_index.requested[index]
                && !result_index.exact.contains_key(&golden_names[index].key)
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

#[derive(Clone, Debug)]
pub(super) struct ParsedVariableName {
    pub(super) key: VariableKey,
}

fn parsed_variable_names_match(left: &ParsedVariableName, right: &ParsedVariableName) -> bool {
    left.key == right.key
}

pub(super) fn variable_name_matches(left: &str, right: &str) -> bool {
    parsed_variable_names_match(&parse_variable_name(left), &parse_variable_name(right))
}

pub(super) fn parse_variable_name(name: &str) -> ParsedVariableName {
    let (part, base) = split_variable_name(name);
    ParsedVariableName {
        key: VariableKey {
            part,
            base: quantity_identity(base),
        },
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
    let result_names = result_index.names;
    let golden_names = golden_index.names;

    let mut pairs = Vec::new();
    let mut seen = HashSet::new();

    for requested in &args.variables {
        let result_indices = result_index.selected(requested);
        let golden_indices = golden_index.selected(requested);

        {
            let meanings: HashSet<_> = result_indices
                .iter()
                .map(|&index| &result_names[index].key.base)
                .chain(
                    golden_indices
                        .iter()
                        .map(|&index| &golden_names[index].key.base),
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

        for result_index in result_indices {
            let mut matched = false;
            for &golden_index in &golden_indices {
                if parsed_variable_names_match(
                    &result_names[result_index],
                    &golden_names[golden_index],
                ) {
                    matched = true;
                    matched_golden.insert(golden_index);
                    if seen.insert((result_index, golden_index)) {
                        pairs.push((result_index, golden_index));
                    }
                }
            }
            if !matched {
                cmp_result.missing(&result.variables[result_index], false, args, section);
            }
        }

        for golden_index in golden_indices {
            if !matched_golden.contains(&golden_index) {
                cmp_result.missing(&golden.variables[golden_index], true, args, section);
            }
        }
    }

    pairs
}
