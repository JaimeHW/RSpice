//! A drawing's directive cards as simulation-plan content.
//!
//! Each analysis card becomes the plan's draft for that analysis, written in
//! the draft's own fields so the plan validates and emits it like one typed
//! by hand. A constant `.param` is a design variable. Solver options and a
//! single `.temp` set the plan's options. A stepped run
//! (`.step`, or a `.temp` list) is an axis of the plan's run set, and a
//! `.meas` card a measurement the plan defines. A transient's stop at steady
//! state, the settings `.options` gives it and its `.wave` files are fields
//! of its draft. Any other card the netlist can carry, a parameter
//! expression, `.model`, `.func` and subcircuit text among them, goes onto
//! the SPICE directive note of the block that held it, which every run of a
//! design holding the drawing writes into its netlist. A card none of these
//! can hold stays on the sheet, with the reason.

use std::collections::HashSet;

use rspice_design::foreign_schematic::{ForeignCard, ForeignCardRole, ForeignTool};
use rspice_design::schematic::component_type::ComponentType;
use rspice_design::schematic::document::SchematicDocument;
use rspice_results::specification::{
    SpecEntry, SpecPointScope, SpecificationDefinition, SpecificationRole,
};
use rspice_simulation_contract::analysis_draft::AnalysisDraft;
use rspice_simulation_contract::analysis_kind::AnalysisKind;
use rspice_simulation_contract::drafts::{TranSetup, TranWaveFile};
use rspice_simulation_contract::options::{IntegrationMethod, SimulationOptions, format_si_value};
use rspice_simulation_contract::run_set::{AxisTarget, RunSetDimension, RunSetDimensionKind};
use rspice_simulation_contract::spice_value::parse_spice_value_checked;
use rspice_vocabulary::property::shown_number_spelling;

/// What a drawing's directives become.
#[derive(Debug, Default)]
pub(super) struct ForeignPlan {
    pub(super) analyses: Vec<(ForeignCard, AnalysisDraft)>,
    /// Constant parameters, as design variables: name and value.
    pub(super) variables: Vec<(String, String)>,
    pub(super) options: SimulationOptions,
    pub(super) temperature: Option<f64>,
    /// Axes of the plan's run set, each with the card that stated it.
    pub(super) sweeps: Vec<(ForeignCard, RunSetDimension)>,
    /// Measurements the plan defines, each with its card.
    pub(super) measurements: Vec<(ForeignCard, SpecificationDefinition)>,
    /// `.include` and `.lib` cards, for the files they name.
    pub(super) includes: Vec<ForeignCard>,
    /// Cards the netlist carries and no plan field holds, the drawing's own
    /// models, subcircuits, functions and parameter expressions among them:
    /// each goes onto the SPICE directive note of the block it came from, so
    /// it reaches the netlists that hold the drawing and no other.
    pub(super) directive_cards: Vec<ForeignCard>,
    /// Cards that stay on the sheet, and why.
    pub(super) kept: Vec<(ForeignCard, String)>,
    /// Words left out of cards that otherwise came across, each sentence
    /// naming the card and the words.
    pub(super) dropped: Vec<String>,
    pub(super) notices: Vec<String>,
}

/// LTspice's and QSPICE's options for their own waveform files and printed
/// numbers, which say nothing about the circuit or its solution.
const OUTPUT_OPTIONS: [&str; 10] = [
    "plotwinsize",
    "numdgt",
    "measdgt",
    "nomarch",
    "plotreltol",
    "plotvntol",
    "plotabstol",
    "nopage",
    "noacct",
    "binary",
];

/// The `.options` keys of LTspice's stop at steady state, which a transient's
/// draft holds.
const STEADY_OPTIONS: [&str; 4] = ["sstol", "ststdelay", "ststclocks", "ststnode"];

/// The plan a drawing's cards state. `tool` wrote the drawing; `document` is
/// the imported drawing, whose sources a stepped source names; `invalid` says
/// why the plan would refuse an analysis draft.
pub(super) fn plan_from_cards(
    cards: Vec<ForeignCard>,
    tool: ForeignTool,
    document: &SchematicDocument,
    invalid: impl Fn(&AnalysisDraft) -> Option<String>,
) -> ForeignPlan {
    let mut plan = ForeignPlan::default();
    let mut steps = Vec::new();
    let mut measurements = Vec::new();
    let mut steady = Vec::new();
    let mut waves = Vec::new();
    // A parameter one card gives as a number and another as an expression
    // keeps both on the sheet, where the later one counts.
    let computed = cards
        .iter()
        .filter(|card| card.role == ForeignCardRole::Parameter)
        .filter_map(|card| parameter_assignments(card).ok())
        .flatten()
        .filter(|(_, value)| parse_spice_value_checked(value).is_err())
        .map(|(name, _)| name.to_ascii_lowercase())
        .collect::<HashSet<_>>();
    for card in cards {
        match card.role {
            ForeignCardRole::Analysis => match analysis_draft(&card, tool) {
                Ok((draft, ignored)) => {
                    if !ignored.is_empty() {
                        plan.dropped.push(format!(
                            "`{}`: `{}` has no RSpice equivalent and was not applied.",
                            card.text,
                            ignored.join(" ")
                        ));
                    }
                    match invalid(&draft) {
                        Some(error) => plan.kept.push((card, error)),
                        None => plan.analyses.push((card, draft)),
                    }
                }
                Err(reason) => plan.kept.push((card, reason)),
            },
            ForeignCardRole::Parameter => parameters(&mut plan, card, &computed),
            ForeignCardRole::Options => options(&mut plan, card, &mut steady),
            ForeignCardRole::Temperature => {
                let values = card
                    .tokens
                    .iter()
                    .skip(1)
                    .map(|word| parse_spice_value_checked(word))
                    .collect::<Result<Vec<_>, _>>();
                match values.as_deref() {
                    Ok([value]) => plan.temperature = Some(*value),
                    Ok([]) | Err(_) => plan.kept.push((
                        card,
                        "it does not list temperatures in degrees Celsius".to_owned(),
                    )),
                    // A list runs every analysis at each temperature, as a
                    // stepped temperature does.
                    Ok(_) => steps.push(card),
                }
            }
            ForeignCardRole::Step => steps.push(card),
            ForeignCardRole::Measurement => measurements.push(card),
            ForeignCardRole::ModelText => plan.directive_cards.push(card),
            ForeignCardRole::Include => plan.includes.push(card),
            // `.backanno` and `.end` tell the source program alone something.
            ForeignCardRole::SourceOnly => {}
            ForeignCardRole::Control => plan
                .kept
                .push((card, "RSpice runs no control scripts".to_owned())),
            ForeignCardRole::Other if card.keyword() == ".wave" => waves.push(card),
            ForeignCardRole::Other => {
                if matches!(
                    card.keyword().as_str(),
                    ".plot" | ".probe" | ".save" | ".print"
                ) {
                    plan.kept.push((
                        card,
                        "RSpice keeps every waveform, and a probe chooses what is plotted"
                            .to_owned(),
                    ));
                } else if let Some(refused) =
                    rspice_design::schematic::spice_directive::refused_directive_lines(&card.text)
                        .into_iter()
                        .next()
                {
                    // A directive note would refuse the card, so it stays.
                    plan.kept.push((card, refused.reason()));
                } else {
                    plan.directive_cards.push(card);
                }
            }
        }
    }
    transient_cards(&mut plan, steady, waves);
    for card in steps {
        match sweep(&card, document) {
            Ok(dimension) => add_sweep(&mut plan, card, dimension),
            Err(reason) => plan.kept.push((card, reason)),
        }
    }
    for card in measurements {
        match measurement(&plan, &card) {
            Ok(definition) => plan.measurements.push((card, definition)),
            Err(reason) => plan.kept.push((card, reason)),
        }
    }
    // A sweep or a measurement applies to the plan's analyses; with none,
    // the source program would run nothing either.
    if plan.analyses.is_empty() {
        let reason = || "the drawing states no analysis it applies to".to_owned();
        let sweeps = std::mem::take(&mut plan.sweeps);
        let measured = std::mem::take(&mut plan.measurements);
        plan.kept
            .extend(sweeps.into_iter().map(|(card, _)| (card, reason())));
        plan.kept
            .extend(measured.into_iter().map(|(card, _)| (card, reason())));
    }
    plan
}

/// A card's text on one line, continuation marks and `;` comments removed.
fn one_line(card: &ForeignCard) -> String {
    card.text
        .lines()
        .map(|line| {
            let line = line.trim();
            let line = line.strip_prefix('+').unwrap_or(line);
            line.split(';').next().unwrap_or_default().trim()
        })
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The run-set axis a `.step` card, or a `.temp` list, states.
fn sweep(card: &ForeignCard, document: &SchematicDocument) -> Result<RunSetDimension, String> {
    let text = one_line(card);
    let words = text.split_whitespace().skip(1).collect::<Vec<_>>();
    if card.keyword() == ".temp" {
        return Ok(axis(RunSetDimensionKind::Temperature, "", &words));
    }
    let lower = |index: usize| words.get(index).map(|word| word.to_ascii_lowercase());
    let (scale, words) = match lower(0).as_deref() {
        Some(scale @ ("lin" | "dec" | "oct")) => (Scale::from(scale), &words[1..]),
        _ => (Scale::Linear, &words[..]),
    };
    let (kind, name, values) = match words {
        [param, name, values @ ..] if param.eq_ignore_ascii_case("param") => {
            (RunSetDimensionKind::Parameter, *name, values)
        }
        [temp, values @ ..] if temp.eq_ignore_ascii_case("temp") => {
            (RunSetDimensionKind::Temperature, "", values)
        }
        [source, values @ ..]
            if values.first().is_some_and(|word| !word.contains('('))
                && independent_source(document, source) =>
        {
            (RunSetDimensionKind::Source, *source, values)
        }
        [source, ..] if is_source_name(source) => {
            return Err(format!(
                "a stepped source sets its DC value, and \u{201c}{source}\u{201d} is not a drawn source with one"
            ));
        }
        _ => {
            return Err(
                "a stepped model parameter has no run-set axis; RSpice steps design variables, \
                 source values and temperature"
                    .to_owned(),
            );
        }
    };
    let values = match values {
        [list, values @ ..] if list.eq_ignore_ascii_case("list") && !values.is_empty() => {
            values.iter().map(|value| (*value).to_owned()).collect()
        }
        [start, stop, increment] => scale.values(start, stop, increment)?,
        _ => {
            return Err("it names neither a value list nor a start, stop and increment".to_owned());
        }
    };
    let values = values.iter().map(String::as_str).collect::<Vec<_>>();
    Ok(axis(kind, name, &values))
}

fn axis(kind: RunSetDimensionKind, name: &str, values: &[&str]) -> RunSetDimension {
    let values = values.iter().map(|value| shown_number_spelling(value));
    let values = values.collect::<Vec<_>>();
    let values = values.iter().map(String::as_str).collect::<Vec<_>>();
    let mut dimension = RunSetDimension::new(String::new(), kind, &values);
    match kind {
        RunSetDimensionKind::Parameter => {
            dimension.name = name.to_owned();
            dimension.target = AxisTarget::Variable {
                name: Some(name.to_owned()),
            };
        }
        RunSetDimensionKind::Source => {
            dimension.name = name.to_owned();
            dimension.target = AxisTarget::Source {
                name: Some(name.to_owned()),
            };
        }
        _ => {}
    }
    dimension
}

fn is_source_name(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|first| matches!(first.to_ascii_uppercase(), 'V' | 'I'))
}

/// Whether the drawing holds an independent source of that name whose value
/// is a DC level, the value a stepped source replaces.
fn independent_source(document: &SchematicDocument, name: &str) -> bool {
    document.components.iter().any(|component| {
        matches!(
            component.kind,
            ComponentType::VoltageSource | ComponentType::CurrentSource
        ) && component.name.eq_ignore_ascii_case(name)
            && {
                let mut words = component.value.split_whitespace();
                let first = words.next().unwrap_or_default();
                let level = if first.eq_ignore_ascii_case("dc") {
                    words.next().unwrap_or_default()
                } else {
                    first
                };
                parse_spice_value_checked(level).is_ok()
            }
    })
}

#[derive(Debug, Clone, Copy)]
enum Scale {
    Linear,
    Decade,
    Octave,
}

impl From<&str> for Scale {
    fn from(word: &str) -> Self {
        match word {
            "dec" => Self::Decade,
            "oct" => Self::Octave,
            _ => Self::Linear,
        }
    }
}

impl Scale {
    /// Most values one stepped axis expands to.
    const MAXIMUM_VALUES: usize = 10_000;

    /// The values from `start` to `stop`, the source program's way: by
    /// `increment` on a linear scale, `increment` points per decade or
    /// octave on a logarithmic one.
    fn values(self, start: &str, stop: &str, increment: &str) -> Result<Vec<String>, String> {
        let number = |word: &str| {
            parse_spice_value_checked(word).map_err(|_| format!("`{word}` is not a number"))
        };
        let (start, stop, increment) = (number(start)?, number(stop)?, number(increment)?);
        let mut values = Vec::new();
        match self {
            Self::Linear => {
                if increment == 0.0 || (stop - start) * increment < 0.0 {
                    return Err("its increment does not lead from start to stop".to_owned());
                }
                let count = ((stop - start) / increment + 1e-9).floor() as usize + 1;
                if count > Self::MAXIMUM_VALUES {
                    return Err(format!("it steps {count} values"));
                }
                values.extend((0..count).map(|index| start + index as f64 * increment));
            }
            Self::Decade | Self::Octave => {
                let base: f64 = if matches!(self, Self::Decade) {
                    10.0
                } else {
                    2.0
                };
                if start <= 0.0 || stop < start || increment < 1.0 {
                    return Err(
                        "a logarithmic step runs upward from a positive start, one point or more \
                         per interval"
                            .to_owned(),
                    );
                }
                let count = ((stop / start).log(base) * increment + 1e-9).floor() as usize + 1;
                if count > Self::MAXIMUM_VALUES {
                    return Err(format!("it steps {count} values"));
                }
                values.extend((0..count).map(|index| start * base.powf(index as f64 / increment)));
            }
        }
        // Thirteen significant digits drop the binary residue of the sums.
        Ok(values
            .into_iter()
            .map(|value| {
                let rounded = format!("{value:.12e}").parse().unwrap_or(value);
                format_si_value(rounded)
            })
            .collect())
    }
}

/// Adds an axis unless another already states its parameter, source or
/// temperature, and makes a stepped parameter the drawing never sets a
/// design variable at its first value.
fn add_sweep(plan: &mut ForeignPlan, card: ForeignCard, mut dimension: RunSetDimension) {
    let taken = plan.sweeps.iter().any(|(_, existing)| {
        existing.kind() == dimension.kind()
            && existing
                .target
                .names_text()
                .eq_ignore_ascii_case(&dimension.target.names_text())
    });
    if taken {
        plan.kept.push((
            card,
            "another card already steps the same quantity".to_owned(),
        ));
        return;
    }
    if dimension.kind() == RunSetDimensionKind::Parameter {
        let name = dimension.name.clone();
        let defined = plan
            .variables
            .iter()
            .any(|(variable, _)| variable.eq_ignore_ascii_case(&name))
            || plan
                .directive_cards
                .iter()
                .any(|card| defines_parameter(&card.text, &name));
        if !defined && let Some(first) = dimension.values().first() {
            plan.variables.push((name, first.lexical.clone()));
        }
    }
    dimension.set_id(format!("dimension-step-{}", plan.sweeps.len() + 1));
    plan.sweeps.push((card, dimension));
}

fn defines_parameter(text: &str, name: &str) -> bool {
    let mut words = text.split_whitespace();
    words
        .next()
        .is_some_and(|word| word.eq_ignore_ascii_case(".param"))
        && words.any(|word| {
            word.split('=')
                .next()
                .is_some_and(|defined| defined.trim().eq_ignore_ascii_case(name))
        })
}

/// The analysis families whose results a `.MEAS` card reads.
const MEASURED_FAMILIES: [&str; 4] = ["TRAN", "AC", "DC", "NOISE"];

/// The plan measurement a `.meas` card defines. A card that names no
/// analysis measures the plan's one measured analysis, as the source
/// program measures whichever analysis it runs.
fn measurement(plan: &ForeignPlan, card: &ForeignCard) -> Result<SpecificationDefinition, String> {
    let text = one_line(card);
    let (_, rest) = text
        .split_once(char::is_whitespace)
        .ok_or_else(|| "it names no measurement".to_owned())?;
    let (first, after_first) = rest
        .trim_start()
        .split_once(char::is_whitespace)
        .ok_or_else(|| "it states no measurement".to_owned())?;
    let named = ["AC", "DC", "OP", "TRAN", "TF", "NOISE"]
        .iter()
        .find(|family| family.eq_ignore_ascii_case(first));
    let (family, body) = match named {
        Some(family) => ((*family).to_owned(), after_first.trim_start()),
        None => match measured_families(plan).as_slice() {
            [family] => ((*family).to_owned(), rest.trim_start()),
            [] => return Err("the test has no analysis it measures".to_owned()),
            _ => {
                return Err(
                    "it names no analysis and the test runs several it could measure".to_owned(),
                );
            }
        },
    };
    if !MEASURED_FAMILIES.contains(&family.as_str()) {
        return Err(format!(
            "RSpice measures transient, AC, DC and noise results, not {family}"
        ));
    }
    if !measured_families(plan).contains(&family.as_str()) {
        return Err(format!("the test runs no {family} analysis"));
    }
    let name = body
        .split_whitespace()
        .next()
        .ok_or_else(|| "it names no measurement".to_owned())?;
    let statement = format!(".MEAS {family} {body}");
    check_measurement(plan, &statement)?;
    let mut definition = SpecificationDefinition::new_from_projection(&SpecEntry {
        measurement: name.to_owned(),
        expression: statement,
        min: None,
        max: None,
        unit: String::new(),
        scope: SpecPointScope::AllPoints,
    });
    definition.define_measurement = true;
    definition.role = SpecificationRole::Informational;
    definition.validate()?;
    Ok(definition)
}

/// The measured families of the plan's analyses, each once.
fn measured_families(plan: &ForeignPlan) -> Vec<&'static str> {
    let mut families = plan
        .analyses
        .iter()
        .filter_map(|(_, draft)| measured_family(draft))
        .collect::<Vec<_>>();
    families.sort_unstable();
    families.dedup();
    families
}

fn measured_family(draft: &AnalysisDraft) -> Option<&'static str> {
    match draft {
        AnalysisDraft::Transient(_) => Some("TRAN"),
        AnalysisDraft::Ac(_) => Some("AC"),
        AnalysisDraft::DcSweep(_) => Some("DC"),
        AnalysisDraft::Noise(_) => Some("NOISE"),
        _ => None,
    }
}

/// Whether the engine reads the statement, beside the plan's parameters and
/// the measurements accepted before it, so a run never meets a card it
/// refuses.
fn check_measurement(plan: &ForeignPlan, statement: &str) -> Result<(), String> {
    let mut deck = String::from("* measurement\nR1 1 0 1\n");
    for (name, value) in &plan.variables {
        deck.push_str(&format!(".param {name}={value}\n"));
    }
    for (_, dimension) in &plan.sweeps {
        if dimension.kind() == RunSetDimensionKind::Parameter
            && let Some(first) = dimension.values().first()
        {
            deck.push_str(&format!(".param {}={}\n", dimension.name, first.lexical));
        }
    }
    let base = deck.clone();
    for card in &plan.directive_cards {
        if matches!(card.keyword().as_str(), ".param" | ".func") {
            deck.push_str(&card.text);
            deck.push('\n');
        }
    }
    // Parameter text the engine reads only in its full deck does not decide
    // a measurement.
    if rspice_core::Netlist::parse(&format!("{deck}.end\n")).is_err() {
        deck = base;
    }
    for (_, accepted) in &plan.measurements {
        deck.push_str(&accepted.expression);
        deck.push('\n');
    }
    deck.push_str(statement);
    deck.push_str("\n.end\n");
    rspice_core::Netlist::parse(&deck)
        .map(|_| ())
        .map_err(|error| format!("RSpice does not read it: {error}"))
}

fn parameters(plan: &mut ForeignPlan, card: ForeignCard, computed: &HashSet<String>) {
    let assignments = match parameter_assignments(&card) {
        Ok(assignments) => assignments,
        Err(reason) => {
            plan.kept.push((card, reason));
            return;
        }
    };
    let mut on_sheet = Vec::new();
    for (name, value) in assignments {
        if parse_spice_value_checked(&value).is_ok()
            && !computed.contains(&name.to_ascii_lowercase())
        {
            // The same assignment written twice is one variable; two that
            // differ both stay, in source order.
            let repeated = plan.variables.iter().any(|(written, was)| {
                written.eq_ignore_ascii_case(&name) && was.eq_ignore_ascii_case(&value)
            });
            if !repeated {
                plan.variables.push((name, shown_number_spelling(&value)));
            }
        } else {
            on_sheet.push((name, value));
        }
    }
    if !on_sheet.is_empty() {
        plan.directive_cards
            .push(parameter_card(card.position, &on_sheet));
    }
}

/// The assignments of a `.param` card, in order.
fn parameter_assignments(card: &ForeignCard) -> Result<Vec<(String, String)>, String> {
    let text = one_line(card);
    let body = text
        .split_once(char::is_whitespace)
        .map_or("", |(_, body)| body);
    assignments(body)
}

/// The `.param` card of `assignments`, written as the netlist reads one.
fn parameter_card(
    position: rspice_design_model::Point,
    assignments: &[(String, String)],
) -> ForeignCard {
    let written = assignments
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>();
    ForeignCard {
        position,
        role: ForeignCardRole::Parameter,
        text: format!(".param {}", written.join(" ")),
        tokens: std::iter::once(".param".to_owned())
            .chain(written)
            .collect(),
    }
}

/// What of a block's own `cards` its netlist carries, as the source program
/// writes them inside the block's subcircuit: its parameters, models,
/// subcircuits and functions, and the nodes it shares, holds or guesses.
pub(super) fn block_directive_cards(cards: &[ForeignCard]) -> Vec<ForeignCard> {
    cards
        .iter()
        .filter_map(|card| match card.role {
            ForeignCardRole::Parameter => Some(parameter_assignments(card).map_or_else(
                |_| card.clone(),
                |assignments| parameter_card(card.position, &assignments),
            )),
            ForeignCardRole::ModelText => Some(card.clone()),
            ForeignCardRole::Other => {
                matches!(card.keyword().as_str(), ".global" | ".ic" | ".nodeset")
                    .then(|| card.clone())
            }
            _ => None,
        })
        .collect()
}

/// The name and value pairs of a `.param` card, written `name=value`,
/// `name = value` or, as LTspice also reads, `name value`. A value in braces,
/// quotes or parentheses runs to its closing mark, and an expression runs
/// across the spaces around its operators (`Vb = Vas / 2`).
fn assignments(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut pairs = Vec::new();
    let mut rest = text.trim_start();
    while !rest.is_empty() {
        let end = rest
            .find(|character: char| character.is_whitespace() || character == '=')
            .unwrap_or(rest.len());
        let name = &rest[..end];
        if name.is_empty()
            || !name.starts_with(|first: char| first.is_ascii_alphabetic() || first == '_')
        {
            return Err(format!("`{rest}` does not start with a parameter name"));
        }
        rest = rest[end..].trim_start();
        rest = rest.strip_prefix('=').unwrap_or(rest).trim_start();
        let length = value_length(rest);
        if length == 0 {
            return Err(format!("\u{201c}{name}\u{201d} is given no value"));
        }
        pairs.push((name.to_owned(), rest[..length].to_owned()));
        rest = rest[length..].trim_start();
    }
    Ok(pairs)
}

/// The length of the value at the start of `text`: through the bracket or
/// quote that closes an opening one, and to the next space that no operator
/// spans otherwise.
fn value_length(text: &str) -> usize {
    const OPERATORS: [char; 13] = [
        '+', '-', '*', '/', '^', '%', '<', '>', '&', '|', '!', '?', ':',
    ];
    let mut depth = 0_usize;
    let mut quoted = false;
    let mut previous = None;
    for (index, character) in text.char_indices() {
        match character {
            '"' => quoted = !quoted,
            '{' | '(' if !quoted => depth += 1,
            '}' | ')' if !quoted => depth = depth.saturating_sub(1),
            _ if character.is_whitespace() && depth == 0 && !quoted => {
                let next = text[index..].trim_start();
                let spanned = previous.is_some_and(|last| OPERATORS.contains(&last) || last == '=')
                    || next.starts_with(OPERATORS)
                    || next.starts_with("==");
                if !spanned {
                    return index;
                }
                continue;
            }
            _ => {}
        }
        previous = Some(character);
    }
    text.len()
}

/// The plan's options an `.options` card sets. Its steady-state settings go
/// to `steady`, each with its card, for the plan's transient.
fn options(plan: &mut ForeignPlan, card: ForeignCard, steady: &mut Vec<(ForeignCard, String)>) {
    let mut unknown = Vec::new();
    let mut output = Vec::new();
    for word in card.tokens.iter().skip(1) {
        let (key, value) = match word.split_once('=') {
            Some((key, value)) => (key.trim().to_ascii_lowercase(), Some(value.trim())),
            None => (word.to_ascii_lowercase(), None),
        };
        if OUTPUT_OPTIONS.contains(&key.as_str()) {
            output.push(word.clone());
            continue;
        }
        if STEADY_OPTIONS.contains(&key.as_str()) && value.is_some() {
            steady.push((card.clone(), word.clone()));
            continue;
        }
        let number = value.and_then(|value| parse_spice_value_checked(value).ok());
        let options = &mut plan.options;
        let applied = match (key.as_str(), number, value) {
            ("reltol", Some(number), _) => {
                options.reltol = number;
                true
            }
            ("abstol", Some(number), _) => {
                options.iabstol = number;
                true
            }
            ("vntol", Some(number), _) => {
                options.vntol = number;
                true
            }
            ("chgtol", Some(number), _) => {
                options.chgtol = number;
                true
            }
            ("gmin", Some(number), _) => {
                options.gmin = number;
                true
            }
            ("trtol", Some(number), _) => {
                options.trtol = Some(number);
                true
            }
            ("tnom", Some(number), _) => {
                options.tnom = number;
                true
            }
            ("itl1", Some(number), _) if number >= 1.0 => {
                options.itl1 = number as usize;
                true
            }
            ("itl4", Some(number), _) if number >= 1.0 => {
                options.itl4 = number as usize;
                true
            }
            ("method", _, Some(method)) => match method.to_ascii_lowercase().as_str() {
                "trap" | "trapezoidal" => {
                    options.method = IntegrationMethod::Trap;
                    true
                }
                "gear" => {
                    options.method = IntegrationMethod::Gear2;
                    true
                }
                "euler" => {
                    options.method = IntegrationMethod::Euler;
                    true
                }
                _ => false,
            },
            _ => false,
        };
        if !applied {
            unknown.push(word.clone());
        }
    }
    if !output.is_empty() {
        plan.notices.push(format!(
            "`{}` sets how the source program writes its own files and has no meaning in RSpice.",
            output.join(" ")
        ));
    }
    if !unknown.is_empty() {
        let mut kept = card;
        kept.text = format!("{} {}", kept.tokens[0], unknown.join(" "));
        plan.kept.push((
            kept,
            "the test's options have no field for these settings".to_owned(),
        ));
    }
}

/// The steady-state settings of `.options` cards, each with its card, and the
/// `.wave` cards, as fields of the plan's first transient: the form's
/// settings and its WAV files. A setting or a file the engine refuses stays
/// on the sheet with the engine's reason. With no transient they pass through
/// onto their block's SPICE directive note, which the engine reads as it
/// would have.
fn transient_cards(
    plan: &mut ForeignPlan,
    steady: Vec<(ForeignCard, String)>,
    waves: Vec<ForeignCard>,
) {
    let transient = plan.analyses.iter_mut().find_map(|(_, draft)| match draft {
        AnalysisDraft::Transient(tran) => Some(tran),
        _ => None,
    });
    let Some(tran) = transient else {
        for (mut card, word) in steady {
            card.text = format!("{} {word}", card.tokens[0]);
            card.tokens = vec![card.tokens[0].clone(), word];
            plan.directive_cards.push(card);
        }
        plan.directive_cards.extend(waves);
        return;
    };
    for (card, word) in steady {
        let (key, value) = word.split_once('=').unwrap_or((word.as_str(), ""));
        let held = tran.steady.clone();
        let field = match key.trim().to_ascii_lowercase().as_str() {
            "sstol" => &mut tran.steady.tolerance,
            "ststdelay" => &mut tran.steady.delay,
            "ststclocks" => &mut tran.steady.cycles,
            _ => &mut tran.steady.node,
        };
        value.trim().clone_into(field);
        if let Some(reason) = steady_refusal(tran) {
            tran.steady = held;
            let mut kept = card;
            kept.text = format!("{} {word}", kept.tokens[0]);
            plan.kept.push((kept, reason));
        }
    }
    for card in waves {
        match wave_file(&card) {
            Ok(file) => tran.wave_files.push(file),
            Err(reason) => plan.kept.push((card, reason)),
        }
    }
}

/// Why the engine refuses `tran`'s steady-state settings, read while the stop
/// is on whether or not its card turns it on.
fn steady_refusal(tran: &TranSetup) -> Option<String> {
    let mut on = TranSetup {
        wave_files: Vec::new(),
        ..tran.clone()
    };
    on.steady.enabled = true;
    on.cards_configuration_error()
}

/// The WAV file a `.wave` card writes, as the engine reads it.
fn wave_file(card: &ForeignCard) -> Result<TranWaveFile, String> {
    use rspice_core::netlist::{Netlist, ParseError};
    let deck = format!("* {}\n{}\n.end\n", card.keyword(), one_line(card));
    let netlist = Netlist::parse(&deck).map_err(|error| match error {
        ParseError::Syntax { message, .. } => message,
        other => other.to_string(),
    })?;
    let file = netlist
        .wave_files
        .into_iter()
        .next()
        .ok_or_else(|| "it names no WAV file".to_owned())?;
    Ok(TranWaveFile {
        file: file.file.to_string(),
        bits: file.bits.to_string(),
        rate: format_si_value(f64::from(file.sample_rate)),
        signals: file.channels,
    })
}

/// A card's number with its scale and without the letters after it, which the
/// program that drew it ignores. LTspice, QSPICE and ngspice read `1MHz` as a
/// millihertz and `10x` as ten, where a deck of RSpice means a megahertz and
/// ten million, and a test takes `1Meg` but not `1MegHz`. `1M`, `10` and
/// `1Meg` are the same number in all of them.
fn source_number(word: &str) -> &str {
    let digits = word
        .trim_end_matches(|letter: char| letter.is_ascii_alphabetic())
        .len();
    let (number, letters) = word.split_at(digits);
    if number.parse::<f64>().is_err() {
        return word;
    }
    let letters = letters.to_ascii_lowercase();
    let scale = if letters.starts_with("meg") || letters.starts_with("mil") {
        3
    } else {
        usize::from(letters.starts_with(['t', 'g', 'k', 'm', 'u', 'n', 'p', 'f']))
    };
    &word[..digits + scale]
}

/// The plan draft for one analysis card, and the card's words RSpice has no
/// equivalent for.
fn analysis_draft(
    card: &ForeignCard,
    tool: ForeignTool,
) -> Result<(AnalysisDraft, Vec<String>), String> {
    let words = &card.tokens[1..]
        .iter()
        .map(|word| source_number(word).to_owned())
        .collect::<Vec<_>>();
    let number = |word: &str| {
        parse_spice_value_checked(word).map_err(|_| format!("`{word}` is not a number"))
    };
    let mut ignored = Vec::new();
    let draft = match card.keyword().as_str() {
        ".tran" => {
            let mut uic = false;
            let mut ramp_supplies = false;
            let mut steady = false;
            let mut nodiscard = None;
            let mut values = Vec::new();
            for word in words {
                match word.to_ascii_lowercase().as_str() {
                    "uic" => uic = true,
                    "steady" => steady = true,
                    "nodiscard" => nodiscard = Some(word.clone()),
                    // QSPICE reads the word and ramps nothing.
                    "startup" if tool == ForeignTool::Ltspice => ramp_supplies = true,
                    "startup" | "step" => ignored.push(word.clone()),
                    _ => values.push(word.as_str()),
                }
            }
            // Keeping the start-up means nothing without the stop at steady
            // state.
            if !steady {
                ignored.extend(nodiscard.take());
            }
            let (step, stop, start, max_step) = match values.as_slice() {
                [stop] => (None, *stop, None, None),
                [step, stop] => (Some(*step), *stop, None, None),
                [step, stop, start] => (Some(*step), *stop, Some(*start), None),
                [step, stop, start, max_step] => {
                    (Some(*step), *stop, Some(*start), Some(*max_step))
                }
                _ => return Err("a transient card names one to four times".to_owned()),
            };
            let stop_time = number(stop)?;
            if let Some(print_step) = step {
                number(print_step)?;
            }
            // LTspice and QSPICE accept the same steps and keep every one of
            // them whatever print step the card states. A plan's outputs need
            // a bounded grid, so this one is fine enough to keep the peaks of
            // those steps, and the solver takes the ceiling the source program
            // would: a 1024th of the stop time, which a stated maximum replaces
            // in LTspice and can only lower in QSPICE.
            let ceiling = stop_time / 1024.0;
            let mut draft = AnalysisDraft::for_kind(AnalysisKind::Transient);
            if let AnalysisDraft::Transient(tran) = &mut draft {
                tran.stop = stop.to_owned();
                tran.step = format_si_value(stop_time / 100_000.0);
                tran.start = start.unwrap_or("0").to_owned();
                tran.max_step = match max_step {
                    Some(stated)
                        if number(stated)? > 0.0
                            && (tool == ForeignTool::Ltspice || number(stated)? < ceiling) =>
                    {
                        stated.to_owned()
                    }
                    _ => format_si_value(ceiling),
                };
                tran.uic = uic;
                tran.ramp_supplies = ramp_supplies;
                // A card that stops at steady state without NODISCARD drops
                // the start-up, as its author meant.
                tran.steady.enabled = steady;
                tran.steady.keep_startup = !steady || nodiscard.is_some();
            }
            draft
        }
        other => rspice_simulation_contract::analysis_card::analysis_words_draft(other, words)?,
    };
    Ok((draft, ignored))
}
