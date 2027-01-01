//! Where a test reads its variables.
//!
//! The name of a variable stands in the values and bounds of other variables,
//! in the number fields of the analyses and in what an analysis sweeps, in
//! the rows of Corners & sweeps, in the voltages a run starts from and in the
//! measurements the specifications define. This is the one list of those
//! places. The count in the Variables table and the rename of a variable both
//! walk it, so that whatever counts as a use follows a rename.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fmt::Arguments;
use std::ops::Range;

use rspice_results::specification::SpecificationDefinition;
use rspice_vocabulary::product::AnalysisInstanceId;

use crate::analysis_draft::AnalysisDraft;
use crate::design_names::DesignNameKind;
use crate::design_variable::{DesignVariable, deck_text};
use crate::design_variable_quantity::DesignVariableQuantity;
use crate::design_variable_resolution::parameters_named_in;
use crate::field_expressions::{expressions_of, number_fields, with_expressions};
use crate::options::{NodeVoltage, SimulationOptions};
use crate::plan_model::SimulationPlan;
use crate::run_set::{AxisTarget, RunSetState};

/// The parts of a test's setup that can read a variable.
#[derive(Debug, Clone, Copy)]
pub struct VariableReaders<'a> {
    pub variables: &'a [DesignVariable],
    pub analyses: &'a SimulationPlan,
    pub run_set: &'a RunSetState,
    pub options: &'a SimulationOptions,
    pub specifications: &'a [SpecificationDefinition],
}

/// Every name a test's setup reads, and where.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VariableUses {
    /// Each name in capitals, as the deck matches it, with its places in
    /// words, in the order of the setup.
    places: BTreeMap<String, Vec<String>>,
}

impl VariableUses {
    /// What `readers` read.
    #[must_use]
    pub fn of(readers: VariableReaders<'_>) -> Self {
        let mut uses = Self::default();
        let mut visit = |place: Arguments<'_>, written: Written, text: &mut String| {
            for name in written.names_in(text) {
                let places = uses.places.entry(name.to_ascii_uppercase()).or_default();
                let place = place.to_string();
                if places.last() != Some(&place) {
                    places.push(place);
                }
            }
        };
        in_variables(&mut readers.variables.to_vec(), &mut visit);
        for (index, instance) in readers.analyses.instances().iter().enumerate() {
            let name = readers
                .analyses
                .instance_list_label(index)
                .unwrap_or_default();
            in_analysis(&name, &mut instance.draft().clone(), &mut visit);
        }
        in_run_set(&mut readers.run_set.clone(), &mut visit);
        in_options(&mut readers.options.clone(), &mut visit);
        in_specifications(&mut readers.specifications.to_vec(), &mut visit);
        uses
    }

    /// Every place that reads `name`, in any case.
    #[must_use]
    pub fn places(&self, name: &str) -> &[String] {
        self.places
            .get(&name.to_ascii_uppercase())
            .map_or(&[], Vec::as_slice)
    }

    /// Add what the test named `test` reads of the names `reads` tells, each
    /// place with the test's name.
    pub fn add_test(&mut self, test: &str, other: &Self, reads: impl Fn(&str) -> bool) {
        for (name, places) in other.places.iter().filter(|(name, _)| reads(name)) {
            self.places
                .entry(name.clone())
                .or_default()
                .extend(places.iter().map(|place| format!("{place} in {test}")));
        }
    }
}

/// A test's setup after a variable took another name: each part in which a
/// place changed.
#[derive(Debug, Clone, Default)]
pub struct RenamedReaders {
    /// The variables whose values or bounds read it. The variable itself
    /// keeps its name here.
    pub variables: Option<Vec<DesignVariable>>,
    pub analyses: Option<SimulationPlan>,
    pub run_set: Option<RunSetState>,
    pub options: Option<SimulationOptions>,
    pub specifications: Option<Vec<SpecificationDefinition>>,
    /// How many places changed.
    pub places: usize,
}

/// `readers` with every place that reads the variable `from` reading `to`.
///
/// # Errors
///
/// Why an analysis does not take its changed settings.
pub fn renamed_readers(
    readers: VariableReaders<'_>,
    from: &str,
    to: &str,
) -> Result<RenamedReaders, String> {
    let places = Cell::new(0);
    let mut visit = |_: Arguments<'_>, written: Written, text: &mut String| {
        if let Some(renamed) = written.renamed(text, from, to) {
            *text = renamed;
            places.set(places.get() + 1);
        }
    };
    let mut variables = readers.variables.to_vec();
    in_variables(&mut variables, &mut visit);
    let mut analyses = readers.analyses.clone();
    let mut analyses_changed = false;
    for instance in readers.analyses.instances() {
        let before = places.get();
        let mut draft = instance.draft().clone();
        in_analysis(instance.display_name(), &mut draft, &mut visit);
        if places.get() > before {
            analyses
                .edit(instance.id(), |held| *held = draft)
                .map_err(|error| error.to_string())?;
            analyses_changed = true;
        }
    }
    let mut run_set = readers.run_set.clone();
    in_run_set(&mut run_set, &mut visit);
    let mut options = readers.options.clone();
    in_options(&mut options, &mut visit);
    let mut specifications = readers.specifications.to_vec();
    in_specifications(&mut specifications, &mut visit);
    Ok(RenamedReaders {
        variables: (variables != readers.variables).then_some(variables),
        analyses: analyses_changed.then_some(analyses),
        run_set: (run_set.dimensions != readers.run_set.dimensions).then_some(run_set),
        options: (start_voltages(&options) != start_voltages(readers.options)).then_some(options),
        specifications: (specifications != readers.specifications).then_some(specifications),
        places: places.get(),
    })
}

/// The way back of [`renamed_readers`]: `readers` as they were before the
/// variable `from` was renamed `to`, when they stood as `before`. A part that
/// is as the rename left it reads what it read then, letter for letter. In a
/// part edited since, every place that reads `to` reads `from`.
///
/// # Errors
///
/// Why an analysis does not take its changed settings.
pub fn readers_before_rename(
    readers: VariableReaders<'_>,
    before: VariableReaders<'_>,
    from: &str,
    to: &str,
) -> Result<RenamedReaders, String> {
    let left = renamed_readers(before, from, to)?;
    let mut back = renamed_readers(readers, to, from)?;

    let left_variables = left.variables.as_deref().unwrap_or(before.variables);
    let mut variables = back
        .variables
        .take()
        .unwrap_or_else(|| readers.variables.to_vec());
    for (held, left) in before.variables.iter().zip(left_variables) {
        let stands = readers.variables.iter().any(|now| {
            now.id == held.id
                && now.expression == left.expression
                && now.allowed_range == left.allowed_range
        });
        for variable in &mut variables {
            if stands && variable.id == held.id {
                variable.expression.clone_from(&held.expression);
                variable.allowed_range.clone_from(&held.allowed_range);
            }
        }
    }
    back.variables = (variables != readers.variables).then_some(variables);

    let left_analyses = left.analyses.as_ref().unwrap_or(before.analyses);
    let mut analyses = back
        .analyses
        .take()
        .unwrap_or_else(|| readers.analyses.clone());
    for held in before.analyses.instances() {
        let settings = |plan: &SimulationPlan| settings_of(plan, held.id());
        if settings(readers.analyses) == settings(left_analyses)
            && settings(&analyses).is_some()
            && settings(&analyses) != settings(before.analyses)
        {
            analyses
                .edit(held.id(), |draft| draft.clone_from(held.draft()))
                .map_err(|error| error.to_string())?;
        }
    }
    back.analyses = readers
        .analyses
        .instances()
        .iter()
        .any(|now| settings_of(&analyses, now.id()) != settings_of(readers.analyses, now.id()))
        .then_some(analyses);

    let left_run_set = left.run_set.as_ref().unwrap_or(before.run_set);
    if readers.run_set.dimensions == left_run_set.dimensions {
        let mut run_set = readers.run_set.clone();
        run_set.dimensions.clone_from(&before.run_set.dimensions);
        back.run_set = (run_set != *readers.run_set).then_some(run_set);
    }

    let left_options = left.options.as_ref().unwrap_or(before.options);
    if start_voltages(readers.options) == start_voltages(left_options) {
        back.options =
            (start_voltages(readers.options) != start_voltages(before.options)).then(|| {
                SimulationOptions {
                    initial_conditions: before.options.initial_conditions.clone(),
                    nodesets: before.options.nodesets.clone(),
                    ..readers.options.clone()
                }
            });
    }

    let left_specifications = left
        .specifications
        .as_deref()
        .unwrap_or(before.specifications);
    let mut specifications = back
        .specifications
        .take()
        .unwrap_or_else(|| readers.specifications.to_vec());
    for (held, left) in before.specifications.iter().zip(left_specifications) {
        let stands = readers.specifications.iter().any(|now| {
            now.id == held.id
                && now.define_measurement == left.define_measurement
                && now.expression == left.expression
        });
        for specification in &mut specifications {
            if stands && specification.id == held.id {
                specification.expression.clone_from(&held.expression);
            }
        }
    }
    back.specifications = (specifications != readers.specifications).then_some(specifications);
    Ok(back)
}

/// What the analysis `id` of `plan` is set to, to compare.
fn settings_of(plan: &SimulationPlan, id: AnalysisInstanceId) -> Option<serde_json::Value> {
    serde_json::to_value(plan.instance(id)?.draft()).ok()
}

/// The voltages a run starts from: its initial conditions and node sets.
fn start_voltages(options: &SimulationOptions) -> [&[NodeVoltage]; 2] {
    [&options.initial_conditions, &options.nodesets]
}

/// Write `to` for the variable `from` in every value and bound of `variables`
/// that reads it. Returns how many changed.
pub fn rename_in_variables(variables: &mut [DesignVariable], from: &str, to: &str) -> usize {
    let mut places = 0;
    in_variables(variables, &mut |_, written, text| {
        if let Some(renamed) = written.renamed(text, from, to) {
            *text = renamed;
            places += 1;
        }
    });
    places
}

/// `expression` with the variable `from` called `to`, or `None` where it does
/// not read it.
#[must_use]
pub fn renamed_in_expression(expression: &str, from: &str, to: &str) -> Option<String> {
    parameters_named_in(expression)
        .iter()
        .any(|name| name.eq_ignore_ascii_case(from))
        .then(|| with_words(expression, name_words(expression), from, to))
        .flatten()
}

/// How a place writes the names it reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Written {
    /// The name and nothing else.
    Name,
    /// A value of this quantity: a number or an expression.
    Value(DesignVariableQuantity),
    /// A number field of an analysis: expressions stand in braces.
    Field,
    /// A `.MEAS` card.
    Card,
}

impl Written {
    fn names_in(self, text: &str) -> Vec<String> {
        match self {
            Self::Name => Some(text.trim())
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .into_iter()
                .collect(),
            Self::Value(quantity) => parameters_named_in(&deck_text(text, quantity)),
            Self::Field => expressions_of(text)
                .into_iter()
                .flat_map(parameters_named_in)
                .collect(),
            Self::Card => card_words(text)
                .into_iter()
                .map(|word| text[word].to_owned())
                .collect(),
        }
    }

    fn renamed(self, text: &str, from: &str, to: &str) -> Option<String> {
        let reads = |names: Vec<String>| names.iter().any(|name| name.eq_ignore_ascii_case(from));
        match self {
            Self::Name => text
                .trim()
                .eq_ignore_ascii_case(from)
                .then(|| to.to_owned()),
            Self::Value(_) => reads(self.names_in(text))
                .then(|| with_words(text, name_words(text), from, to))
                .flatten(),
            Self::Field => with_expressions(text, &mut |expression| {
                renamed_in_expression(expression, from, to)
            }),
            Self::Card => with_words(text, card_words(text), from, to),
        }
    }
}

type Visit<'v> = dyn FnMut(Arguments<'_>, Written, &mut String) + 'v;

fn in_variables(variables: &mut [DesignVariable], visit: &mut Visit<'_>) {
    for variable in variables {
        let name = &variable.name;
        visit(
            format_args!("variable {name}"),
            Written::Value(variable.quantity),
            &mut variable.expression,
        );
        if let Some(range) = &mut variable.allowed_range {
            let bound = Written::Value(variable.quantity);
            visit(
                format_args!("variable {name} minimum"),
                bound,
                &mut range.minimum,
            );
            visit(
                format_args!("variable {name} maximum"),
                bound,
                &mut range.maximum,
            );
        }
    }
}

fn in_analysis(name: &str, draft: &mut AnalysisDraft, visit: &mut Visit<'_>) {
    number_fields(draft, &mut |field, text| {
        visit(format_args!("{name} {field}"), Written::Field, text);
    });
    let over = match draft {
        AnalysisDraft::Ac(setup) => setup.over.as_mut(),
        AnalysisDraft::Noise(setup) => setup.over.as_mut(),
        _ => None,
    };
    if let Some(sweep) = over.filter(|sweep| !sweep.is_temperature()) {
        visit(
            format_args!("swept by {name}"),
            Written::Name,
            &mut sweep.variable,
        );
    }
    // A DC sweep steps a source, a part's parameter or a variable. Where a
    // variable has the name, that is what the deck steps.
    for field in draft.design_name_fields_mut() {
        if field.kind == DesignNameKind::Swept && field.read {
            visit(format_args!("swept by {name}"), Written::Name, field.value);
        }
    }
}

fn in_run_set(run_set: &mut RunSetState, visit: &mut Visit<'_>) {
    for row in &mut run_set.dimensions {
        let AxisTarget::Variable { name: Some(name) } = &mut row.target else {
            continue;
        };
        let before = name.clone();
        visit(
            format_args!("row {} of Corners & sweeps", row.name),
            Written::Name,
            name,
        );
        // A row that goes by the name of its variable keeps going by it.
        if *name != before && row.name.eq_ignore_ascii_case(&before) {
            row.name.clone_from(name);
        }
    }
}

fn in_options(options: &mut SimulationOptions, visit: &mut Visit<'_>) {
    let voltage = Written::Value(DesignVariableQuantity::Voltage);
    for row in &mut options.initial_conditions {
        visit(
            format_args!("initial condition of {}", row.net),
            voltage,
            &mut row.value,
        );
    }
    for row in &mut options.nodesets {
        visit(
            format_args!("node set of {}", row.net),
            voltage,
            &mut row.value,
        );
    }
}

fn in_specifications(specifications: &mut [SpecificationDefinition], visit: &mut Visit<'_>) {
    for specification in specifications {
        if specification.define_measurement {
            visit(
                format_args!("measurement {}", specification.measurement),
                Written::Card,
                &mut specification.expression,
            );
        }
    }
}

/// `text` with those of `words` that are `from` in any case written `to`, or
/// `None` where none is.
fn with_words(text: &str, words: Vec<Range<usize>>, from: &str, to: &str) -> Option<String> {
    let mut renamed = None;
    // From the last word on, so that the places of the ones before it hold.
    for word in words.into_iter().rev() {
        if text[word.clone()].eq_ignore_ascii_case(from) {
            renamed
                .get_or_insert_with(|| text.to_owned())
                .replace_range(word, to);
        }
    }
    renamed
}

/// The functions whose brackets hold nets and parts, not values.
const PROBES: [&str; 18] = [
    "V", "VM", "VP", "VR", "VI", "VDB", "I", "IM", "IP", "IR", "II", "IDB", "IB", "IC", "ID", "IE",
    "IG", "IS",
];

/// Where the words of an expression stand that can be the name of a variable:
/// whole words, and none that is a number with its suffix, the name of a
/// function, a part of a name with dots in it, text in double quotes, or a
/// net or a part inside a voltage or a current.
fn name_words(text: &str) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    // A letter outside ASCII, as the micro sign of a number is, belongs to
    // the word it stands in.
    let in_a_word =
        |byte: &u8| byte.is_ascii_alphanumeric() || !byte.is_ascii() || b"_.#$".contains(byte);
    let past = |from: usize, last: u8| {
        bytes[from..]
            .iter()
            .position(|byte| *byte == last)
            .map_or(bytes.len(), |at| from + at + 1)
    };
    let mut words = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'"' => at = past(at + 1, b'"'),
            // A device's own quantity, as `@m1[id]`.
            b'@' => at = past(at + 1, b']'),
            byte if in_a_word(&byte) => {
                let start = at;
                at = bytes[start..]
                    .iter()
                    .position(|byte| !in_a_word(byte))
                    .map_or(bytes.len(), |length| start + length);
                let word = &text[start..at];
                let rest = text[at..].trim_start();
                if rest.starts_with('(') {
                    if PROBES.iter().any(|probe| probe.eq_ignore_ascii_case(word)) {
                        at = past(at, b')');
                    }
                } else if !byte.is_ascii_digit() && !word.contains(['.', '#', '$']) {
                    words.push(start..at);
                }
            }
            _ => at += 1,
        }
    }
    words
}

/// The words of a `.MEAS` card that say what it measures.
const MEASURE_WORDS: [&str; 26] = [
    "TRIG",
    "TARG",
    "FIND",
    "WHEN",
    "AT",
    "RISE",
    "FALL",
    "CROSS",
    "LAST",
    "FROM",
    "TO",
    "TD",
    "VAL",
    "AVG",
    "MAX",
    "MIN",
    "PP",
    "RMS",
    "INTEG",
    "INTEGRAL",
    "DERIV",
    "DERIVATIVE",
    "PARAM",
    "EXPR",
    "MINVAL",
    "GOAL",
];

/// Where the words of a `.MEAS` card stand that can be the name of a
/// variable: those of its expressions, past the card's own name, its analysis
/// and the measurement's name.
fn card_words(card: &str) -> Vec<Range<usize>> {
    let head = card
        .split_inclusive(char::is_whitespace)
        .scan(0, |words, piece| {
            if !piece.trim().is_empty() {
                *words += 1;
            }
            (*words <= 3).then_some(piece.len())
        })
        .sum::<usize>();
    let body = &card[head..];
    name_words(body)
        .into_iter()
        .filter(|word| {
            let before = &body[..word.start];
            let within = before.matches('{').count() > before.matches('}').count()
                || before.matches('\'').count() % 2 == 1;
            let after = body[word.end..].trim_start();
            let is_a_key = after.starts_with('=') && !after.starts_with("==");
            let is = |held: &&str| held.eq_ignore_ascii_case(&body[word.clone()]);
            // What stands after an equals sign or an operator is a value,
            // whatever it is called. `RISE=LAST` counts the edges.
            let is_a_value = before.trim_end().ends_with(['=', '+', '-', '*', '/']) && !is(&"LAST");
            within || is_a_value || !(is_a_key || MEASURE_WORDS.iter().any(is))
        })
        .map(|word| head + word.start..head + word.end)
        .collect()
}

#[cfg(test)]
mod tests;
