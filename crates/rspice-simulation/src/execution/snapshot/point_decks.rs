//! The deck of each point of a run set.
//!
//! The points of a run set differ in a few cards: a source's value, a
//! parameter, a trial's draws. Their decks are made from one deck for each
//! choice of model sections, which is read once however many points read
//! those sections: that one reading says which sources the deck holds, what
//! each is and what it is set to, and every point is a few lines beside it.

use super::*;
use crate::netlist_preparation::{
    SupplySource, infer_nominal_supply_voltage, nominal_supply_voltage,
};
use rspice_core::netlist::{Element, ElementKind, SourceSpec};
use std::ops::Range;

/// Reads a deck of a point.
pub(super) type ReadDeck<'a> =
    &'a (dyn Fn(&str) -> Result<rspice_core::Netlist, PreparationError> + Sync);

/// Read `deck` under `limits`, the limits its run executes under. A
/// statistical value reads as its nominal one: a trial's draws are its own.
pub(super) fn read(
    deck: &str,
    limits: rspice_core::ResourceLimits,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
) -> Result<rspice_core::Netlist, PreparationError> {
    use rspice_core::netlist::{NetlistParseOptions, StatisticalParamMode};
    rspice_core::Netlist::parse_with_options_and_abort(
        deck,
        NetlistParseOptions {
            resource_limits: limits,
            statistical_mode: StatisticalParamMode::Nominal,
            ..Default::default()
        },
        abort,
    )
    .map_err(|error| {
        PreparationError::from_parse(
            PreparationStage::Netlist,
            "The netlist of a run point could not be read",
            error,
        )
    })
}

/// A point's deck, and what its rows are set against.
pub(super) struct PointDeck {
    /// The deck, where it is not the run's own.
    pub(super) deck: Option<TaskDeck>,
    /// The supply the point's listed voltage is scaled from: the voltage its
    /// own deck gives its supplies before a trial spreads it, so a single
    /// supply runs at exactly the voltage listed. `None` where no row sets
    /// one.
    pub(super) nominal_supply_voltage: Option<f64>,
    /// The deck its sections make, by its place in [`PointDecks::sections`].
    section: usize,
}

/// The decks of a run's points.
pub(super) struct PointDecks {
    points: Vec<PointDeck>,
    sections: Vec<SectionDeck>,
}

/// The deck of one choice of model sections.
struct SectionDeck {
    deck: TaskDeck,
    /// The sources a row sets, by their names in lower case.
    sources: HashMap<String, SourceCard>,
    /// Whether the deck asks for draws and names no seed for them.
    draws_without_seed: bool,
}

/// What a section's deck holds under the name of a source a row sets.
#[derive(Default)]
struct SourceCard {
    /// Its card's line in the deck, where the card is on one.
    line: Option<Range<usize>>,
    /// Whether an independent source of either kind has the name.
    independent: bool,
    /// Whether it is an independent voltage source.
    voltage_source: bool,
    /// Whether the source states a DC value to replace.
    states_dc: bool,
    /// The DC value a supply row scales, as the deck's parameters make it.
    supply: Option<SupplyVoltage>,
}

/// A source's DC value, and whether its card states it as a number, which no
/// parameter moves.
#[derive(Clone, Copy)]
struct SupplyVoltage {
    volts: f64,
    stated: bool,
}

impl PointDecks {
    /// The decks of `points`, made of `run`, the run's own, and of the
    /// model-library Verilog-A their sections name. `at_once` decks are read
    /// at a time, and `abort` is asked before each deck and each point.
    pub(super) fn of(
        run: &TaskDeck,
        points: &[PreparedPvtPoint],
        corner_veriloga: &CornerVerilogARuntimes,
        read: ReadDeck<'_>,
        at_once: usize,
        abort: &dyn rspice_core::abort_signal::AbortSignal,
    ) -> Result<Self, PreparationError> {
        // Every choice of sections, in the order of its first point.
        let mut chosen: Vec<&PreparedPvtPoint> = Vec::new();
        let mut place = HashMap::new();
        let mut of_point = Vec::with_capacity(points.len());
        for point in points {
            if point.corner_contract.is_none() && point.voltage.is_some() {
                return Err(PreparationError::new(
                    PreparationStage::AnalysisPlan,
                    "A run point sets a supply voltage but belongs to no corner, so it was not run.",
                ));
            }
            let contract = point.corner_contract.as_ref().map(Arc::as_ptr);
            of_point.push(
                *place.entry((contract, &point.sections)).or_insert_with(|| {
                    chosen.push(point);
                    chosen.len() - 1
                }),
            );
        }
        let mut names: HashSet<String> = HashSet::new();
        for point in points {
            for (name, _) in &point.source_overrides {
                names.insert(name.to_ascii_lowercase());
            }
            if point.voltage.is_some() {
                names.extend(
                    point
                        .supply_source_names
                        .iter()
                        .map(|name| name.to_ascii_lowercase()),
                );
            }
        }
        // A run's own seed is asked for only where a point can want one.
        let seeds = points
            .iter()
            .any(|point| point.run_set_point_key.is_some() && point.monte_carlo.is_none());
        let sections = each_deck::each_deck(
            chosen,
            at_once,
            abort,
            |point| {
                PreparationError::check_abort(abort)?;
                let deck = section_text(run, point, corner_veriloga, abort)?;
                SectionDeck::read(deck, &names, seeds, read)
            },
            |_| {},
        )?;

        let mut decks = Vec::with_capacity(points.len());
        for (point, &at) in points.iter().zip(&of_point) {
            PreparationError::check_abort(abort)?;
            let section = &sections[at];
            let mut deck = section.deck.clone();
            for (name, value) in &point.source_overrides {
                section.set_source(&mut deck, name, value)?;
            }
            deck.before_end(&parameter_cards(&point.parameter_overrides));
            decks.push(deck);
        }
        let nominal = nominal_supplies(points, &of_point, &sections, &decks, read, at_once, abort)?;

        let mut made = Vec::with_capacity(points.len());
        for (((point, section), mut deck), nominal_supply_voltage) in
            points.iter().zip(of_point).zip(decks).zip(nominal)
        {
            // A trial's deck carries its trial: the lines that name the trial
            // and the statistical parameters it draws. A point of a deck that
            // draws and names no seed takes one of its own, the same in
            // whatever order the points run.
            match (&point.monte_carlo, &point.run_set_point_key) {
                (Some((_, lines)), _) => deck.before_end(lines.trim_end()),
                (None, Some(key)) if sections[section].draws_without_seed => {
                    deck.before_end(&format!(".options seed={}", seed_of(key)));
                }
                _ => {}
            }
            made.push(PointDeck {
                deck: (!deck.is(run)).then_some(deck),
                nominal_supply_voltage,
                section,
            });
        }
        Ok(Self {
            points: made,
            sections,
        })
    }

    pub(super) fn point(&self, index: usize) -> &PointDeck {
        &self.points[index]
    }

    /// Freeze the temperature and the supply of the point at `index` into
    /// `deck`, a deck made of the point's own, for a task whose service reads
    /// them there and nowhere else.
    ///
    /// The supplies are scaled in their cards: a number is written scaled,
    /// and an expression as itself times the scale, which each trial draws
    /// for itself.
    pub(super) fn write_environment(
        &self,
        index: usize,
        deck: &mut TaskDeck,
        environment: &crate::runner::AnalysisExecutionEnvironment,
    ) -> Result<(), PreparationError> {
        let count = self.points.len();
        let refuse = |stage, what: String| {
            PreparationError::new(stage, format!("Point {}/{count} {what}", index + 1))
        };
        let plan = PreparationStage::AnalysisPlan;
        if !environment.temperature_celsius.is_finite()
            || environment.temperature_celsius <= -273.15
        {
            return Err(refuse(plan, "has an invalid temperature".to_owned()));
        }
        match (
            environment.supply_voltage,
            environment.nominal_supply_voltage,
        ) {
            (None, None) => {}
            (Some(supply), Some(nominal)) => {
                if !supply.is_finite() || supply <= 0.0 || !nominal.is_finite() || nominal <= 0.0 {
                    return Err(refuse(
                        plan,
                        "has an invalid supply or nominal voltage".to_owned(),
                    ));
                }
                let section = &self.sections[self.points[index].section];
                for name in &environment.supply_source_names {
                    section.scale_source(deck, name, supply / nominal)?;
                }
            }
            _ => {
                return Err(refuse(
                    plan,
                    "must give supply and nominal voltage together".to_owned(),
                ));
            }
        }
        deck.before_end(&format!(
            ".OPTIONS TEMP={}",
            environment.temperature_celsius
        ));
        Ok(())
    }
}

/// The seed the point `key` names draws from.
fn seed_of(key: &str) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in key.bytes() {
        hash = (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193);
    }
    hash & 0x7fff_ffff
}

/// The run's deck with the model sections of `point`: its process's model
/// cards, and the model-library Verilog-A its sections name.
fn section_text(
    run: &TaskDeck,
    point: &PreparedPvtPoint,
    corner_veriloga: &CornerVerilogARuntimes,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
) -> Result<TaskDeck, PreparationError> {
    let Some(contract) = point.corner_contract.as_ref() else {
        return Ok(run.clone());
    };
    let source = crate::netlist_preparation::materialize_corner_process_source(
        run.shared(),
        &contract.config,
        &point.sections,
        abort,
    )
    .map_err(|error| {
        PreparationError::check_abort(abort)
            .err()
            .unwrap_or_else(|| {
                PreparationError::new(
                    PreparationStage::ModelBindings,
                    format!(
                        "Failed to read the model sections {}: {error}",
                        point.sections.words()
                    ),
                )
            })
    })?;
    let source = corner_veriloga.bind_sections(source, &point.sections)?;
    Ok(if source == **run.shared() {
        run.clone()
    } else {
        TaskDeck::whole(source)
    })
}

/// The nominal supply of each point whose supply a row sets, `None` for the
/// others. It is read off the section's deck. Only where the point sets a
/// supply to an expression, or a parameter that may move one, is a deck read
/// for it, once for all the points that set the same.
fn nominal_supplies(
    points: &[PreparedPvtPoint],
    of_point: &[usize],
    sections: &[SectionDeck],
    decks: &[TaskDeck],
    read: ReadDeck<'_>,
    at_once: usize,
    abort: &dyn rspice_core::abort_signal::AbortSignal,
) -> Result<Vec<Option<f64>>, PreparationError> {
    let plan = |error: crate::error::ServiceRunError| {
        PreparationError::new(PreparationStage::AnalysisPlan, error.to_string())
    };
    let mut nominal = vec![None; points.len()];
    let mut moved: Vec<(usize, Vec<usize>)> = Vec::new();
    let mut alike = HashMap::new();
    for (index, (point, &at)) in points.iter().zip(of_point).enumerate() {
        if point.voltage.is_none() {
            continue;
        }
        let section = &sections[at];
        let moves = !point.parameter_overrides.is_empty();
        if section.states(&decks[index], &point.supply_source_names, moves) {
            nominal[index] = Some(
                nominal_supply_voltage(&point.supply_source_names, abort, |name| {
                    section.supply(&decks[index], name)
                })
                .map_err(plan)?,
            );
            continue;
        }
        let group = *alike
            .entry((
                at,
                &point.source_overrides,
                &point.parameter_overrides,
                &point.supply_source_names,
            ))
            .or_insert_with(|| {
                moved.push((index, Vec::new()));
                moved.len() - 1
            });
        moved[group].1.push(index);
    }
    let first = moved.iter().map(|(first, _)| *first).collect();
    let read_out = each_deck::each_deck(
        first,
        at_once,
        abort,
        |index: usize| {
            PreparationError::check_abort(abort)?;
            let parsed = read(&decks[index].text())?;
            infer_nominal_supply_voltage(&parsed, &points[index].supply_source_names, abort)
                .map_err(plan)
        },
        |_| {},
    )?;
    for ((_, group), volts) in moved.into_iter().zip(read_out) {
        for index in group {
            nominal[index] = Some(volts);
        }
    }
    Ok(nominal)
}

impl SectionDeck {
    /// `deck`, read once for what the points' rows set: the sources `names`
    /// names, in lower case, and, where `seeds`, whether it draws without a
    /// seed. A deck nothing of which is asked is not read.
    fn read(
        deck: TaskDeck,
        names: &HashSet<String>,
        seeds: bool,
        read: ReadDeck<'_>,
    ) -> Result<Self, PreparationError> {
        if names.is_empty() && !seeds {
            return Ok(Self {
                deck,
                sources: HashMap::new(),
                draws_without_seed: false,
            });
        }
        use rspice_core::netlist::StatisticalParamMode;
        let parsed = read(&deck.text())?;
        let mut lines = source_lines(deck.shared(), names);
        let mut sources = HashMap::with_capacity(names.len());
        for element in &parsed.elements {
            let name = element.name.to_ascii_lowercase();
            if names.contains(&name) && !sources.contains_key(&name) {
                let line = lines.remove(&name);
                let card = SourceCard::of(element, line, deck.shared());
                sources.insert(name, card);
            }
        }
        Ok(Self {
            draws_without_seed: parsed.params.statistical_mode() == StatisticalParamMode::Sample
                && parsed.options.seed.is_none(),
            deck,
            sources,
        })
    }

    fn source(&self, name: &str) -> Option<&SourceCard> {
        self.sources.get(&name.to_ascii_lowercase())
    }

    /// The card a point's `deck` put in place of `card`, where a source row
    /// of the point set it.
    fn set_card<'a>(&self, deck: &'a TaskDeck, card: &SourceCard) -> Option<&'a str> {
        let line = card.line.as_ref()?;
        let text = deck.at(line);
        (text != &self.deck.shared()[line.clone()]).then_some(text)
    }

    /// Whether what the supplies `names` are set to in `deck` is known
    /// without reading that deck: each as a number on the card the point set,
    /// or as the section's deck was read, where the point sets no parameter
    /// (`moves`) or the card states a number.
    fn states(&self, deck: &TaskDeck, names: &[String], moves: bool) -> bool {
        names
            .iter()
            .filter_map(|name| self.source(name))
            .all(|card| match self.set_card(deck, card) {
                Some(text) => value_stated(text).is_some(),
                None => !moves || card.supply.is_some_and(|supply| supply.stated),
            })
    }

    /// What the supply `name` is set to in `deck`, a deck of this section
    /// that may set the source's value itself.
    fn supply(&self, deck: &TaskDeck, name: &str) -> SupplySource {
        let Some(card) = self.source(name) else {
            return SupplySource::Absent;
        };
        if !card.voltage_source {
            return SupplySource::NotVoltage;
        }
        // A source row of the point may set the supply first.
        SupplySource::Voltage(match self.set_card(deck, card) {
            Some(text) => value_stated(text),
            None => card.supply.map(|supply| supply.volts),
        })
    }

    /// Set the source `name` of `deck` to `value`.
    fn set_source(
        &self,
        deck: &mut TaskDeck,
        name: &str,
        value: &str,
    ) -> Result<(), PreparationError> {
        let refuse = |stage, what: &str| {
            Err(PreparationError::new(
                stage,
                format!("Source {name:?} {what}"),
            ))
        };
        let plan = PreparationStage::AnalysisPlan;
        let Some(card) = self.source(name) else {
            return refuse(plan, "is not in the deck");
        };
        if !card.independent {
            return refuse(plan, "is not an independent source");
        }
        if !card.states_dc {
            return refuse(plan, "has no explicit DC value to replace");
        }
        self.write_value(deck, name, card, |_| Ok(value.to_owned()))
    }

    /// Multiply the DC value of the supply `name` of `deck` by `scale`.
    fn scale_source(
        &self,
        deck: &mut TaskDeck,
        name: &str,
        scale: f64,
    ) -> Result<(), PreparationError> {
        let absent = SourceCard::default();
        let card = self.source(name).unwrap_or(&absent);
        self.write_value(deck, name, card, |value| match stated_number(value) {
            Some(volts) if (volts * scale).is_finite() => Ok((volts * scale).to_string()),
            Some(_) => Err(PreparationError::new(
                PreparationStage::AnalysisPlan,
                format!(
                    "The supply {name} is too large to be scaled to the voltages listed for it."
                ),
            )),
            None => Ok(format!("{{({})*{scale}}}", bare_expression(value))),
        })
    }

    /// Write what `value` makes of the DC value on the card of `name`.
    fn write_value(
        &self,
        deck: &mut TaskDeck,
        name: &str,
        card: &SourceCard,
        value: impl FnOnce(&str) -> Result<String, PreparationError>,
    ) -> Result<(), PreparationError> {
        let place = card.line.clone().and_then(|line| {
            let at = value_of(deck.at(&line))?;
            Some((line, at))
        });
        let Some((line, at)) = place else {
            return Err(PreparationError::new(
                PreparationStage::Netlist,
                format!("The card for source {name:?} cannot be found"),
            ));
        };
        let mut text = deck.at(&line).to_owned();
        let written = value(&text[at.clone()])?;
        text.replace_range(at, &written);
        deck.set_line(line, text);
        Ok(())
    }
}

impl SourceCard {
    /// What `element` is, its card on `line` of the deck's `text`.
    fn of(element: &Element, line: Option<Range<usize>>, text: &str) -> Self {
        let (spec, voltage_source) = match &element.kind {
            ElementKind::VoltageSource(spec) => (spec, true),
            ElementKind::CurrentSource(spec) => (spec, false),
            _ => {
                return Self {
                    line,
                    ..Self::default()
                };
            }
        };
        let stated = line
            .as_ref()
            .is_some_and(|line| value_stated(&text[line.clone()]).is_some());
        let volts = match spec {
            SourceSpec::Dc(volts) => Some(*volts),
            SourceSpec::DcAc { dc_value, .. } => Some(*dc_value),
            _ => None,
        };
        Self {
            line,
            independent: true,
            voltage_source,
            states_dc: states_dc(spec),
            supply: volts.map(|volts| SupplyVoltage { volts, stated }),
        }
    }
}

/// Whether a source's card states a DC value.
fn states_dc(spec: &SourceSpec) -> bool {
    match spec {
        SourceSpec::Dc(_)
        | SourceSpec::DcAc { .. }
        | SourceSpec::DcTransient { .. }
        | SourceSpec::DcAcTransient { .. } => true,
        SourceSpec::Distortion { inner, .. } | SourceSpec::RfPort { inner, .. } => states_dc(inner),
        _ => false,
    }
}

/// The `.param` cards of `overrides`.
fn parameter_cards(overrides: &[(String, String)]) -> String {
    overrides
        .iter()
        .map(|(name, value)| format!(".param {name}={value}\n"))
        .collect()
}

/// The lines of `text` outside its subcircuits that hold the cards `names`
/// names, in lower case, each with the `+` lines it goes on in and without
/// its last line ending.
fn source_lines(text: &str, names: &HashSet<String>) -> HashMap<String, Range<usize>> {
    let mut lines: HashMap<String, Range<usize>> = HashMap::with_capacity(names.len());
    let mut inside_subcircuit = false;
    // The card a `+` line goes on with, where it is one of `names`.
    let mut open: Option<String> = None;
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let card = line.trim_end_matches(['\r', '\n']);
        let first = card.split_whitespace().next().unwrap_or_default();
        if first.starts_with('+') {
            if let Some(range) = open.as_ref().and_then(|name| lines.get_mut(name)) {
                range.end = start + card.len();
            }
            start += line.len();
            continue;
        }
        // An empty line or a comment stands between a card and its `+` lines
        // without ending it.
        if !first.is_empty() && !first.starts_with(['*', ';', '$']) {
            open = None;
        }
        if first.eq_ignore_ascii_case(".subckt") {
            inside_subcircuit = true;
        } else if first.eq_ignore_ascii_case(".ends") {
            inside_subcircuit = false;
        } else if !inside_subcircuit && !first.is_empty() {
            let name = first.to_ascii_lowercase();
            if names.contains(&name) && !lines.contains_key(&name) {
                lines.insert(name.clone(), start..start + card.len());
                open = Some(name);
            }
        }
        start += line.len();
    }
    lines
}

/// Where the DC value stands on a source's card: behind the word `DC`, or
/// the first word behind the source's two nodes.
fn value_of(card: &str) -> Option<Range<usize>> {
    let words = words_of(card);
    let word = |at: &Range<usize>| &card[at.clone()];
    let fields = words.get(3..)?;
    for (index, at) in fields.iter().enumerate() {
        if word(at).eq_ignore_ascii_case("dc") {
            return fields[index + 1..]
                .iter()
                .find(|at| word(at) != "=")
                .cloned();
        }
        if word(at)
            .get(..3)
            .is_some_and(|key| key.eq_ignore_ascii_case("dc="))
            && at.len() > 3
        {
            return Some(at.start + 3..at.end);
        }
    }
    fields.first().cloned()
}

/// The words of a card, each in its place. An expression in braces,
/// brackets or quotes is one word. A comment ends its line, and the `+` that
/// begins a line the card goes on in is no word.
fn words_of(card: &str) -> Vec<Range<usize>> {
    let mut words = Vec::new();
    let mut start = None;
    let mut depth = 0usize;
    let mut quoted = false;
    let mut comment = false;
    let mut opening = false;
    for (at, character) in card.char_indices() {
        if character == '\n' {
            (comment, opening) = (false, true);
        } else if comment {
            continue;
        } else if opening && !character.is_whitespace() {
            opening = false;
            comment = character == '*';
            if matches!(character, '+' | '*') {
                continue;
            }
        }
        let inside = quoted || depth > 0;
        match character {
            '\'' => quoted = !quoted,
            '{' | '(' if !quoted => depth += 1,
            '}' | ')' if !quoted => depth = depth.saturating_sub(1),
            ';' if !inside => {
                words.extend(start.take().map(|start| start..at));
                comment = true;
                continue;
            }
            '$' if !inside && start.is_none() => {
                comment = true;
                continue;
            }
            _ => {}
        }
        if character.is_whitespace() && !inside {
            words.extend(start.take().map(|start| start..at));
        } else {
            start.get_or_insert(at);
        }
    }
    words.extend(start.map(|start| start..card.len()));
    words
}

/// The DC value a source's card states, where it is a number.
fn value_stated(card: &str) -> Option<f64> {
    value_of(card).and_then(|at| stated_number(&card[at]))
}

/// The number `value` states, where it is one and not an expression.
fn stated_number(value: &str) -> Option<f64> {
    let digits = value.strip_prefix(['-', '+']).unwrap_or(value);
    (digits.starts_with(|first: char| first.is_ascii_digit() || first == '.')
        && digits
            .chars()
            .all(|character| character.is_alphanumeric() || matches!(character, '.' | '-' | '+')))
    .then(|| rspice_core::netlist::lexer::parse_spice_value(value).ok())
    .flatten()
}

/// `value`, the expression a card writes in braces or quotes, as part of
/// another.
fn bare_expression(value: &str) -> String {
    let mut open = false;
    value
        .chars()
        .map(|character| match character {
            '{' => '(',
            '}' => ')',
            '\'' => {
                open = !open;
                if open { '(' } else { ')' }
            }
            other => other,
        })
        .collect()
}
