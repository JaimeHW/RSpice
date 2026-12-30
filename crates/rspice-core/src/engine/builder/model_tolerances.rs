//! Drawing PSpice's `DEV` and `LOT` spreads into a flattened deck.
//!
//! A `LOT` number belongs to the card and a `DEV` number to one device, so a
//! device whose card states a `DEV` gets a card of its own, the way a Spectre
//! mismatch variable gives it one. Every number follows from the trial, the
//! card or device and the parameter alone, so neither the order the devices
//! are built in nor the workers a study runs on can change it.

use super::*;
use crate::netlist::{ModelDef, ModelTolerance, ModelToleranceScope, ToleranceTrial};
use std::collections::HashMap;

/// The cards of a deck by the names an element can find them under.
struct Cards {
    /// Where the card each name stands for is, upper case.
    named: HashMap<String, usize>,
    /// The cards of each bin family, by the family's name.
    families: HashMap<String, Vec<usize>>,
}

impl Cards {
    fn of(models: &[ModelDef]) -> Self {
        let mut named = HashMap::with_capacity(models.len());
        let mut families = HashMap::<String, Vec<usize>>::new();
        for (index, model) in models.iter().enumerate() {
            let name = model.name.to_ascii_uppercase();
            for family in crate::netlist::model_bin::bin_family_names(&name) {
                families.entry(family.to_owned()).or_default().push(index);
            }
            named.entry(name).or_insert(index);
        }
        Self { named, families }
    }

    /// The card `name` stands for, or the cards of the bin family it does.
    fn find(&self, name: &str) -> Vec<usize> {
        let name = name.to_ascii_uppercase();
        match self.named.get(&name) {
            Some(&index) => vec![index],
            None => self.families.get(&name).cloned().unwrap_or_default(),
        }
    }
}

/// The name of the card an element is built from, whatever builds it.
pub(crate) fn element_card(kind: &ElementKind) -> Option<&str> {
    match kind {
        ElementKind::Xspice { model, .. } => Some(model),
        ElementKind::Subcircuit { subckt_name, .. } => Some(subckt_name),
        other => element_model_name(other),
    }
}

fn element_card_mut(kind: &mut ElementKind) -> Option<&mut String> {
    match kind {
        ElementKind::Xspice { model, .. } => Some(model),
        ElementKind::Subcircuit { subckt_name, .. } => Some(subckt_name),
        other => element_model_name_mut(other),
    }
}

/// The `DEV` and `LOT` spreads of every card of `netlist` that an element of
/// `elements` is built from or that is one of `part_cards`, the cards of
/// functional parts the instances were placed from.
pub(crate) fn used_model_tolerances(
    netlist: &Netlist,
    scoped_models: &[ModelDef],
    elements: &[Element],
    part_cards: &[String],
) -> Vec<ModelTolerance> {
    let mut models: Vec<&ModelDef> = netlist.models.iter().chain(scoped_models).collect();
    models.retain(|model| !model.tolerances.is_empty());
    if models.is_empty() {
        return Vec::new();
    }
    let stated: Vec<ModelDef> = models.into_iter().cloned().collect();
    let cards = Cards::of(&stated);
    let mut found = Vec::<ModelTolerance>::new();
    let mut seen = HashSet::new();
    let of_elements = elements
        .iter()
        .filter_map(|element| element_card(&element.kind));
    for name in of_elements.chain(part_cards.iter().map(String::as_str)) {
        for index in cards.find(name) {
            if seen.insert(index) {
                for tolerance in &stated[index].tolerances {
                    if !found.contains(tolerance) {
                        found.push(tolerance.clone());
                    }
                }
            }
        }
    }
    found
}

/// Give every device whose card states a spread the card this trial draws
/// for it.
pub(super) fn draw_model_tolerances(
    netlist: &mut Netlist,
    elements: &mut [Element],
    trial: &ToleranceTrial,
    abort: &dyn AbortSignal,
) -> Result<(), SimulationError> {
    let cards = Cards::of(&netlist.models);
    let mut lots = HashMap::<String, String>::new();
    let mut recorded = HashSet::<(String, String)>::new();
    for (position, element) in elements.iter_mut().enumerate() {
        if position.is_multiple_of(256) {
            check_build_abort(abort)?;
        }
        let device = element.name.clone();
        let Some(name) = element_card_mut(&mut element.kind) else {
            continue;
        };
        let found = cards.find(name);
        let states = |wanted: ModelToleranceScope| {
            found.iter().any(|&index| {
                netlist.models[index]
                    .tolerances
                    .iter()
                    .any(|tolerance| tolerance.scope == wanted)
            })
        };
        let of_its_own = trial.device && states(ModelToleranceScope::Device);
        let of_its_lot = trial.lot && states(ModelToleranceScope::Lot);
        if !of_its_own && !of_its_lot {
            continue;
        }
        if !of_its_own && let Some(drawn) = lots.get(&name.to_ascii_uppercase()) {
            name.clone_from(drawn);
            continue;
        }
        let owner = if of_its_own { device.as_str() } else { "lot" };
        let drawn_name = format!("{name}@{owner}");
        for index in found {
            let mut card = netlist.models[index].clone();
            // A bin keeps its number, so the family is still one.
            card.name = format!(
                "{drawn_name}{}",
                &card.name[name.len().min(card.name.len())..]
            );
            trial
                .draw_into(&mut card, &netlist.options, &device, &mut recorded)
                .map_err(SimulationError::Circuit)?;
            netlist.models.push(card);
        }
        if !of_its_own {
            lots.insert(name.to_ascii_uppercase(), drawn_name.clone());
        }
        *name = drawn_name;
    }
    Ok(())
}
