//! Which random spreads a circuit writes and uses.
//!
//! This is the one place that decides what a Monte Carlo study varies. A
//! circuit that writes a spread its devices use has exactly those redrawn in
//! every trial; the generic spread over the circuit's parameters stands in
//! only for a circuit that writes none, or joins where a study asks for it.
//!
//! To know what the devices use, the circuit is read once more with every
//! random value followed from the function that draws it, through the
//! parameters made from it, to the elements and model cards that read it. A
//! spread an included library merely defines reaches none of them.

use super::*;
use crate::analysis::monte_carlo::{VariedSpread, readable};
use crate::engine::builder::{
    element_card, element_statistical_expressions, map_build_parse_error, spectre_mismatch_reads,
    used_model_tolerances,
};
use crate::engine::sensitivity::ReplayCapture;
use crate::netlist::expr::{ParameterReach, ParameterReachSite};
use crate::netlist::{
    Element, FlattenerConfig, ModelDef, ModelTolerance, ModelToleranceScope, ParamContext,
    ParametricValue, SpectreVariationScope, StatisticalParamMode, ToleranceLaw,
    flatten_netlist_with_parameter_direction,
};
use std::collections::{BTreeMap, BTreeSet};

/// When a study adds its own spread to a circuit's parameters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GenericSpread {
    /// Only where the circuit writes no spread its devices use.
    #[default]
    WhereNoneIsWritten,
    /// The study names a law, a size or parameters, so the parameters vary
    /// beside the spreads the circuit writes.
    Requested,
}

/// The seed a trial, by its zero-based number, draws the source's random
/// functions from.
pub const fn monte_carlo_deck_trial_seed(base: u64, trial: usize) -> u64 {
    let mut z = base.wrapping_add((trial as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

impl GenericSpread {
    /// What a `.MC` card asks for.
    #[must_use]
    pub const fn of_card(card: &crate::netlist::MonteCarloCommand) -> Self {
        if card.states_spread {
            Self::Requested
        } else {
            Self::WhereNoneIsWritten
        }
    }
}

/// What every trial of a study varies, settled once for the whole study, so
/// that one run trial by trial does not read its circuit again to know it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettledSpreads {
    /// Whether each trial reads the source again for its random functions.
    pub functions: bool,
    /// Whether the generic spread varies the circuit's parameters.
    pub parameters: bool,
}

/// The spreads a circuit writes that its devices use.
#[derive(Debug, Clone, Default)]
pub(super) struct WrittenSpreads {
    /// Whether a random function of the source reaches a device, so a trial
    /// has to read the source again.
    pub(super) redraws_source: bool,
    /// The variables of the circuit's Spectre statistics a device reads.
    spectre: BTreeSet<String>,
    /// The `.TOLERANCE` parameters a device reads.
    parts: BTreeSet<String>,
    pub(super) tolerances: Vec<ModelTolerance>,
    /// Parameters made from random values, each with the parameter whose own
    /// line writes the spread and the words that say where.
    carrying: BTreeMap<String, (String, String)>,
    /// What the random functions the devices use vary.
    quantities: Vec<VariedQuantity>,
    /// Every parameter name made from a random value, whoever reads it.
    random: BTreeSet<String>,
    /// Those of them a device uses.
    used: BTreeSet<String>,
    /// The models the devices are built from, upper case.
    models: HashSet<String>,
}

impl WrittenSpreads {
    /// Whether the circuit has a spread of its own.
    pub(super) fn any(&self) -> bool {
        self.redraws_source
            || !self.spectre.is_empty()
            || !self.parts.is_empty()
            || !self.tolerances.is_empty()
    }

    /// Whether `parameter`, upper case, takes its value from a random one.
    pub(super) fn carries(&self, parameter: &str) -> bool {
        self.carrying.contains_key(parameter)
    }

    /// Whether a device reads the `.TOLERANCE` parameter `parameter`.
    pub(super) fn uses_part(&self, parameter: &str) -> bool {
        self.parts.contains(parameter)
    }

    /// Why a study cannot vary `parameter` itself: it has a spread of its own.
    pub(super) fn refusal(&self, parameter: &str) -> Option<String> {
        let (origin, place) = self.carrying.get(parameter)?;
        Some(if origin == parameter {
            format!(
                "{parameter} cannot be named among the parameters to vary, because its own \
                 spread is already written {place}. Leave the name out, or give {parameter} a \
                 plain value."
            )
        } else {
            format!(
                "{parameter} cannot be named among the parameters to vary, because it follows \
                 {origin}, whose own spread is already written {place}. Leave the name out, or \
                 give {origin} a plain value."
            )
        })
    }

    /// Whether a device uses what a random function of the source varies.
    fn uses(&self, quantity: &VariedQuantity) -> bool {
        match &quantity.owner {
            DrawOwner::Model(name) => stands_for(&self.models, name),
            DrawOwner::Global | DrawOwner::Instance(_) => {
                let parameter = definition(quantity);
                self.used.contains(&parameter) || !self.random.contains(&parameter)
            }
        }
    }

    /// The spreads the circuit writes, in words. `drawn` is what the trials
    /// recorded, which holds also what is drawn while a circuit is built.
    pub(super) fn in_words(
        &self,
        netlist: &Netlist,
        drawn: &[VariedQuantity],
        worst_case: bool,
    ) -> Vec<VariedSpread> {
        // A spread of no size is written, and moves nothing.
        let mut words: Vec<VariedSpread> = self
            .tolerances
            .iter()
            .filter(|tolerance| tolerance.value != ParametricValue::Resolved(0.0))
            .map(|tolerance| tolerance_in_words(netlist, tolerance, worst_case))
            .collect();
        for (scope, shared) in [
            (SpectreVariationScope::Process, "once for the circuit"),
            (SpectreVariationScope::Mismatch, "for each instance"),
        ] {
            let varied = netlist
                .spectre_statistics
                .varied_quantities(scope, &netlist.params, &BTreeMap::new())
                .unwrap_or_default();
            words.extend(
                varied
                    .iter()
                    .filter(|(variable, _)| self.spectre.contains(&variable.to_ascii_uppercase()))
                    .map(|(_, quantity)| VariedSpread {
                        shared: shared.to_owned(),
                        ..VariedSpread::of_quantity(quantity, worst_case)
                    }),
            );
        }
        let mut said: HashSet<_> = self.quantities.iter().map(VariedQuantity::key).collect();
        let mut functions: Vec<&VariedQuantity> = self.quantities.iter().collect();
        // The rest of what the trials recorded is said above, or is the
        // study's own spread.
        let from_a_function = |quantity: &VariedQuantity| {
            let parameter = definition(quantity);
            quantity.kind != DrawKind::Tolerance
                && !parameter.ends_with(" DEV")
                && !parameter.ends_with(" LOT")
                && (quantity.owner != DrawOwner::Global || self.random.contains(&parameter))
                && !netlist
                    .spectre_statistics
                    .variations
                    .iter()
                    .any(|variation| variation.parameter.eq_ignore_ascii_case(&parameter))
        };
        for quantity in drawn {
            if from_a_function(quantity) && self.uses(quantity) && said.insert(quantity.key()) {
                functions.push(quantity);
            }
        }
        functions.retain(|quantity| quantity.spread.value() != 0.0);
        words.extend(functions_in_words(&functions, worst_case));
        words
    }
}

/// The parameter whose definition drew `quantity`, upper case. A definition
/// that draws more than once numbers its later draws.
fn definition(quantity: &VariedQuantity) -> String {
    let parameter = quantity.parameter.to_ascii_uppercase();
    match parameter.rsplit_once(' ') {
        Some((name, number)) if number.bytes().all(|byte| byte.is_ascii_digit()) => name.to_owned(),
        _ => parameter,
    }
}

/// What random functions vary, in words. What many instances draw by one law
/// is said once for all of them.
fn functions_in_words(functions: &[&VariedQuantity], worst_case: bool) -> Vec<VariedSpread> {
    /// How many instances are still named one by one.
    const NAMED: usize = 3;
    let mut groups: Vec<Vec<(&str, VariedSpread)>> = Vec::new();
    let mut found = HashMap::<(String, String), usize>::new();
    for quantity in functions {
        let words = VariedSpread::of_quantity(quantity, worst_case);
        let DrawOwner::Instance(path) = &quantity.owner else {
            groups.push(vec![("", words)]);
            continue;
        };
        let inside = path.rsplit_once('.').map(|(_, name)| format!("{name} "));
        let shared = format!("{}{}", inside.unwrap_or_default(), quantity.parameter);
        let group = *found
            .entry((shared.to_ascii_uppercase(), words.law.clone()))
            .or_insert_with(|| {
                groups.push(Vec::new());
                groups.len() - 1
            });
        groups[group].push((path, words));
    }
    let mut said = Vec::with_capacity(groups.len());
    for group in groups {
        if group.len() <= NAMED {
            said.extend(group.into_iter().map(|(_, words)| words));
            continue;
        }
        let count = group.len();
        if let Some((path, words)) = group.into_iter().next() {
            // Every name but the instance's own path is the same.
            let parent = path.rfind('.').map_or(path.len() + 1, |dot| dot + 1);
            said.push(VariedSpread {
                quantity: words.quantity[parent.min(words.quantity.len())..].to_owned(),
                law: words.law,
                shared: format!("one for each of {count} instances, such as {path}"),
            });
        }
    }
    said
}

fn tolerance_in_words(
    netlist: &Netlist,
    tolerance: &ModelTolerance,
    worst_case: bool,
) -> VariedSpread {
    let width = match &tolerance.value {
        ParametricValue::Resolved(width) => readable(*width),
        _ => "an amount each instance sets".to_owned(),
    };
    let size = if tolerance.percent {
        format!("{width} %")
    } else {
        width
    };
    let law = match netlist.options.tolerance_law(tolerance) {
        Ok(ToleranceLaw::Listed(law)) if !worst_case => {
            format!("the distribution {}, {size}", law.name)
        }
        _ if worst_case => format!("one of the two ends, plus or minus {size}"),
        Ok(ToleranceLaw::Gaussian) => {
            format!("Gaussian, {size} (1 sigma, cut off at 3 sigma)")
        }
        _ => format!("uniform, plus or minus {size}"),
    };
    let shared = match (tolerance.scope, tolerance.generator) {
        (ModelToleranceScope::Device, None) => "for each device".to_owned(),
        (ModelToleranceScope::Device, Some(generator)) => {
            format!("for each device, by its number of generator {generator}")
        }
        (ModelToleranceScope::Lot, None) => "once for all devices of the model".to_owned(),
        (ModelToleranceScope::Lot, Some(generator)) => {
            format!("once for all models that share generator {generator}")
        }
    };
    VariedSpread {
        quantity: format!(
            "{} {}",
            crate::netlist::name_without_branches(&tolerance.card),
            tolerance.parameter
        ),
        law,
        shared,
    }
}

impl Engine {
    /// Settle what the trials of `study` on `netlist` vary, and whether the
    /// circuit writes a spread of its own that its devices use.
    pub fn settle_monte_carlo_spreads(
        &self,
        netlist: &Netlist,
        study: &MonteCarloStudyConfig,
        abort: &dyn AbortSignal,
    ) -> Result<(SettledSpreads, bool), SimulationError> {
        let active = self.deck_at_temperature(netlist, study.environment.as_ref(), abort)?;
        let written = self.written_spreads(active.as_deref().unwrap_or(netlist), abort)?;
        if let Some(refusal) = study
            .parameter_filter
            .iter()
            .find_map(|name| written.refusal(&name.trim().to_ascii_uppercase()))
        {
            return Err(SimulationError::Circuit(refusal));
        }
        Ok((
            SettledSpreads {
                functions: written.redraws_source,
                parameters: study.generic_spread == GenericSpread::Requested
                    || !study.parameter_filter.is_empty()
                    || !written.any(),
            },
            written.any(),
        ))
    }

    /// The spreads `netlist` writes that its devices use. The circuit is read
    /// once for it, which costs what one trial costs before it is solved.
    pub(super) fn written_spreads(
        &self,
        netlist: &Netlist,
        abort: &dyn AbortSignal,
    ) -> Result<WrittenSpreads, SimulationError> {
        let mut parts: Vec<String> = netlist
            .options
            .part_tolerances
            .iter()
            .filter(|part| part.relative > 0.0)
            .map(|part| part.parameter.clone())
            .collect();
        parts.sort();
        let recorder = DrawRecorder::new();
        let recording = recorder.install();
        let traced = if netlist.source_text.is_some() {
            Some(self.read_following_random_values(netlist, &parts, abort)?)
        } else {
            None
        };
        let deck = traced.as_ref().unwrap_or(netlist);
        deck.params.restart_statistical_stream();
        let (flattened, _) = flatten_netlist_with_parameter_direction(
            deck,
            FlattenerConfig {
                max_depth: self.config.resource_limits.max_hierarchy_depth,
                max_elements: self.config.resource_limits.max_flattened_elements,
                ..FlattenerConfig::default()
            },
            abort,
        )
        .map_err(|error| map_build_parse_error("subcircuit flattening", error))?;
        drop(recording);
        let elements = flattened.elements;
        let scoped = flattened.scoped_models;
        let part_cards = flattened.part_cards;
        let mut found = WrittenSpreads {
            tolerances: used_model_tolerances(deck, &scoped, &elements, &part_cards),
            models: elements
                .iter()
                .filter_map(|element| element_card(&element.kind))
                .chain(part_cards.iter().map(String::as_str))
                .map(str::to_ascii_uppercase)
                .collect(),
            ..WrittenSpreads::default()
        };
        for tolerance in &found.tolerances {
            deck.options
                .tolerance_law(tolerance)
                .map_err(SimulationError::Circuit)?;
        }
        if !deck.spectre_statistics.variations.is_empty() {
            found.spectre = self.spectre_variables_read(deck, &scoped, &elements, abort)?;
        }
        let reach = traced
            .as_ref()
            .and_then(|deck| deck.params.parameter_reach());
        match reach {
            Some(reach) => {
                let mut read = found.names_devices_read(&reach, &elements);
                read.extend(names_left_to_the_build(
                    &deck.params,
                    &elements,
                    deck.models
                        .iter()
                        .chain(&scoped)
                        .filter(|model| stands_for(&found.models, &model.name)),
                    &reach,
                ));
                found.follow(&reach, &read, &parts, recorder.take());
            }
            None => found.parts.extend(parts.iter().cloned()),
        }
        // The run temperature reaches the devices without being read.
        if netlist.params.is_temperature_default("TEMP") && parts.iter().any(|part| part == "TEMP")
        {
            found.parts.insert("TEMP".to_owned());
        }
        found.note_declared(netlist);
        Ok(found)
    }

    /// `netlist` read again with its random values followed; its parameter
    /// scope holds what they reach.
    fn read_following_random_values(
        &self,
        netlist: &Netlist,
        parts: &[String],
        abort: &dyn AbortSignal,
    ) -> Result<Netlist, SimulationError> {
        // A part's parameter stands at its nominal value, and is followed.
        let nominal: Vec<(String, Value)> = parts
            .iter()
            .filter_map(|part| {
                let value = if part == "TEMP" && netlist.params.is_temperature_default(part) {
                    self.resolved_temperature_celsius(netlist)
                } else {
                    netlist.params.get(part)?
                };
                Some((part.clone(), value))
            })
            .collect();
        Self::replay_parameter_overrides_with_seed(
            netlist,
            &nominal,
            ReplayCapture {
                temperature: self.replay_temperature(netlist, None),
                random_values: Some(parts),
                statistical_mode: Some(StatisticalParamMode::Sample),
                ..ReplayCapture::default()
            },
            None,
            self.config.resource_limits,
            abort,
        )
        .map(|(deck, _)| deck)
    }

    /// The variables of the circuit's Spectre statistics that reach a device.
    fn spectre_variables_read(
        &self,
        netlist: &Netlist,
        scoped: &[ModelDef],
        elements: &[Element],
        abort: &dyn AbortSignal,
    ) -> Result<BTreeSet<String>, SimulationError> {
        let mut read = BTreeSet::new();
        let mut unsettled = Vec::new();
        for variation in &netlist.spectre_statistics.variations {
            // A plan bound to a circuit that has no source is taken as used:
            // the circuit's values do not say what they were read from.
            if netlist
                .params
                .expression_references_spectre_statistics(&variation.parameter)
            {
                unsettled.push(variation.parameter.clone());
            } else {
                read.insert(variation.parameter.to_ascii_uppercase());
            }
        }
        if !unsettled.is_empty() {
            let mut deck = netlist.clone();
            deck.models.extend(scoped.iter().cloned());
            let reads = spectre_mismatch_reads(
                &deck,
                elements,
                &unsettled,
                self.config_for_deck(netlist).temperature,
                abort,
            )?;
            read.extend(
                reads
                    .values()
                    .flatten()
                    .map(|variable| variable.to_ascii_uppercase()),
            );
        }
        Ok(read)
    }
}

impl WrittenSpreads {
    /// The spreads of a trial whose study settled what they are.
    pub(super) fn settled(netlist: &Netlist, settled: SettledSpreads) -> Self {
        let mut found = Self {
            redraws_source: settled.functions,
            tolerances: netlist
                .models
                .iter()
                .flat_map(|model| model.tolerances.iter().cloned())
                .collect(),
            ..Self::default()
        };
        found.note_declared(netlist);
        found
    }

    /// Note the parameters a statistics block and `.TOLERANCE` lines vary.
    fn note_declared(&mut self, netlist: &Netlist) {
        for variation in &netlist.spectre_statistics.variations {
            let name = variation.parameter.to_ascii_uppercase();
            self.carrying.insert(
                name.clone(),
                (name, "in the circuit's statistics block".to_owned()),
            );
        }
        for part in &netlist.options.part_tolerances {
            if part.relative > 0.0 {
                self.carrying.insert(
                    part.parameter.clone(),
                    (part.parameter.clone(), "on a .TOLERANCE line".to_owned()),
                );
            }
        }
    }

    /// Settle what the names in `read`, which the devices read, make used.
    fn follow(
        &mut self,
        reach: &ParameterReach,
        read: &BTreeSet<String>,
        parts: &[String],
        drawn: TrialDraws,
    ) {
        self.used = reach.made_from_all(read);
        self.redraws_source = self.used.contains("");
        self.parts = parts
            .iter()
            .filter(|part| self.used.contains(*part))
            .cloned()
            .collect();
        for name in reach.made_from.keys() {
            self.random.insert(name.clone());
            if let Some(origin) = reach.draws_itself(name) {
                let place = reach.written_at.get(&origin).map_or_else(
                    || "in the circuit".to_owned(),
                    |place| format!("at {place}"),
                );
                self.carrying.insert(name.clone(), (origin, place));
            }
        }
        self.quantities = drawn
            .draws
            .into_iter()
            .map(|draw| draw.quantity)
            .filter(|quantity| self.uses(quantity))
            .collect();
    }

    /// The carrying names the circuit's elements, used models and start-up and
    /// temperature cards read, the empty one for a value they draw themselves.
    fn names_devices_read(&self, reach: &ParameterReach, elements: &[Element]) -> BTreeSet<String> {
        if !reach.refusals.is_empty() {
            return reach.made_from.keys().cloned().collect();
        }
        let mut instances = HashSet::<String>::new();
        for element in elements {
            let mut path = element.name.as_str();
            while let Some((parent, _)) = path.rsplit_once('.') {
                if !instances.insert(parent.to_ascii_uppercase()) {
                    break;
                }
                path = parent;
            }
        }
        let mut read = BTreeSet::new();
        for site in &reach.sites {
            match site {
                // An instance reads what the elements inside it read, and they
                // are listed themselves.
                ParameterReachSite::Element { path, names } => {
                    if !instances.contains(&path.to_ascii_uppercase()) {
                        read.extend(names.iter().cloned());
                    }
                }
                ParameterReachSite::Model { name, names } => {
                    if stands_for(&self.models, name) {
                        read.extend(names.iter().cloned());
                    }
                }
                ParameterReachSite::Card {
                    head,
                    in_subcircuit: false,
                    names,
                    ..
                } if card_shapes_the_circuit(head) => read.extend(names.iter().cloned()),
                ParameterReachSite::Card { .. } => {}
            }
        }
        read.extend(
            reach
                .unattributed
                .iter()
                .filter_map(|place| place.split_once(" at ").map(|(name, _)| name.to_owned())),
        );
        read
    }
}

/// Whether the card `name` is one of `models`, or a bin of one.
fn stands_for(models: &HashSet<String>, name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    models.contains(&name)
        || name.rsplit_once('.').is_some_and(|(family, bin)| {
            bin.bytes().all(|byte| byte.is_ascii_digit()) && models.contains(family)
        })
}

/// Whether a root card with this first word gives the circuit a value: an
/// element, or a card that sets its temperature, its start or its options.
/// The elements of an `X` line are listed by themselves.
fn card_shapes_the_circuit(head: &str) -> bool {
    match head.strip_prefix('.') {
        None => !head.starts_with('X'),
        Some(command) => {
            command.starts_with("OPT")
                || matches!(
                    command,
                    "TEMP" | "IC" | "INITCOND" | "NODESET" | "IF" | "ELSEIF"
                )
        }
    }
}

/// The names made from random values that the build of `elements` and `models`
/// still reads, in the expressions the reading of the circuit left to it.
fn names_left_to_the_build<'a>(
    params: &ParamContext,
    elements: &[Element],
    models: impl Iterator<Item = &'a ModelDef>,
    reach: &ParameterReach,
) -> BTreeSet<String> {
    elements
        .iter()
        .flat_map(|element| element_statistical_expressions(&element.kind))
        .chain(models.flat_map(|model| {
            model
                .expr_params
                .iter()
                .map(|(_, expression)| expression.as_str())
        }))
        .flat_map(|expression| {
            params.random_values_in(expression, |name| reach.made_from.contains_key(name))
        })
        .collect()
}
