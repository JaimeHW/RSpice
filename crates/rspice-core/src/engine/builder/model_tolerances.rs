//! Drawing PSpice's `DEV` and `LOT` spreads into a flattened deck.
//!
//! A `LOT` number belongs to the card and a `DEV` number to one device, so a
//! device whose card states a `DEV` gets a card of its own, the way a Spectre
//! mismatch variable gives it one. Every number follows from the trial, the
//! card or device and the parameter alone, so neither the order the devices
//! are built in nor the workers a study runs on can change it.

use super::*;
use crate::netlist::{
    ModelDef, ModelTolerance, ModelToleranceScope, ParametricValue, ToleranceTrial,
};
use crate::statistical_draws::{
    Draw, DrawDistribution, DrawKind, DrawOwner, DrawSpread, VariedQuantity,
};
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

/// The trial a build draws the spreads for: the one its caller set, or the
/// trial the deck names, whose process part is the lot and whose mismatch
/// part is each device's own.
pub(super) fn tolerance_trial(netlist: &Netlist) -> Option<ToleranceTrial> {
    netlist.tolerance_trial.or_else(|| {
        let trial = netlist.spectre_statistics.trial?;
        Some(ToleranceTrial {
            seed: trial.seed,
            run: trial.run,
            sampling: trial.sampling,
            device: trial.mismatch,
            lot: trial.process,
            ends: false,
        })
    })
}

/// Every card of `netlist` an element of `elements` is built from that states
/// a `DEV` or `LOT` spread.
pub(crate) fn used_model_tolerances(
    netlist: &Netlist,
    scoped_models: &[ModelDef],
    elements: &[Element],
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
    for element in elements {
        let Some(name) = element_card(&element.kind) else {
            continue;
        };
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
            draw_card(&netlist.options, &mut card, trial, &device, &mut recorded)?;
            netlist.models.push(card);
        }
        if !of_its_own {
            lots.insert(name.to_ascii_uppercase(), drawn_name.clone());
        }
        *name = drawn_name;
    }
    Ok(())
}

/// Move `card`'s parameters by the numbers `trial` draws for `device`.
fn draw_card(
    options: &crate::netlist::SimulationOptions,
    card: &mut ModelDef,
    trial: &ToleranceTrial,
    device: &str,
    recorded: &mut HashSet<(String, String)>,
) -> Result<(), SimulationError> {
    // Both spreads of a parameter are taken from its nominal and added.
    let mut shifts = Vec::<(String, Value, Value)>::new();
    for tolerance in std::mem::take(&mut card.tolerances) {
        let drawn = match tolerance.scope {
            ModelToleranceScope::Device => trial.device,
            ModelToleranceScope::Lot => trial.lot,
        };
        let ParametricValue::Resolved(width) = tolerance.value else {
            return Err(SimulationError::Circuit(format!(
                "The {} spread of {} in model {} has no value yet",
                tolerance.scope.keyword(),
                tolerance.parameter,
                crate::netlist::name_without_branches(&tolerance.card)
            )));
        };
        if !drawn || width == 0.0 {
            continue;
        }
        let law = options
            .tolerance_law(&tolerance)
            .map_err(SimulationError::Circuit)?;
        let deviation = trial.deviation(&law, &tolerance, device);
        let (relative, absolute) = if tolerance.percent {
            (deviation * width / 100.0, 0.0)
        } else {
            (0.0, deviation * width)
        };
        record_tolerance(
            card, &tolerance, trial, &law, width, relative, absolute, device, recorded,
        );
        match shifts
            .iter_mut()
            .find(|(parameter, _, _)| *parameter == tolerance.parameter)
        {
            Some((_, r, a)) => {
                *r += relative;
                *a += absolute;
            }
            None => shifts.push((tolerance.parameter, relative, absolute)),
        }
    }
    for (parameter, relative, absolute) in shifts {
        for (_, value) in card
            .params
            .iter_mut()
            .filter(|(name, _)| name.eq_ignore_ascii_case(&parameter))
        {
            *value += *value * relative + absolute;
        }
        // A value that waits for the temperature is moved when it is known.
        for (_, expression) in card
            .expr_params
            .iter_mut()
            .filter(|(name, _)| name.eq_ignore_ascii_case(&parameter))
        {
            *expression = format!("(({expression})*{:e}+({absolute:e}))", 1.0 + relative);
        }
    }
    Ok(())
}

/// Record one number of a trial that keeps what it draws: a lot's under its
/// card, a device's under the device.
#[allow(clippy::too_many_arguments)]
fn record_tolerance(
    card: &ModelDef,
    tolerance: &ModelTolerance,
    trial: &ToleranceTrial,
    law: &crate::netlist::ToleranceLaw,
    width: Value,
    relative: Value,
    absolute: Value,
    device: &str,
    recorded: &mut HashSet<(String, String)>,
) {
    if !crate::statistical_draws::is_recording() {
        return;
    }
    let card_name = crate::netlist::name_without_branches(&tolerance.card).into_owned();
    let (owner, kind, key) = match tolerance.scope {
        ModelToleranceScope::Lot => (
            DrawOwner::Model(card_name.clone()),
            DrawKind::Process,
            card_name,
        ),
        ModelToleranceScope::Device => (
            DrawOwner::Instance(device.to_owned()),
            DrawKind::Mismatch,
            device.to_owned(),
        ),
    };
    // A parameter with both spreads varies by two numbers, each of its own.
    let parameter = format!("{} {}", tolerance.parameter, tolerance.scope.keyword());
    if !recorded.insert((key, parameter.clone())) {
        return;
    }
    let nominal = card
        .params
        .iter()
        .rev()
        .find(|(name, _)| name.eq_ignore_ascii_case(&tolerance.parameter))
        .map(|&(_, value)| value);
    // A value still to be computed is recorded as the factor it moves by.
    let is_factor = nominal.is_none() && tolerance.percent;
    let base = if is_factor {
        1.0
    } else {
        nominal.unwrap_or(0.0)
    };
    let half = if tolerance.percent {
        base.abs() * width / 100.0
    } else {
        width
    };
    let distribution = match law {
        _ if trial.ends => DrawDistribution::TwoPoint,
        crate::netlist::ToleranceLaw::Uniform => DrawDistribution::Uniform,
        crate::netlist::ToleranceLaw::Gaussian => DrawDistribution::Gaussian,
        crate::netlist::ToleranceLaw::Listed(_) => DrawDistribution::Listed,
    };
    crate::statistical_draws::record(|| Draw {
        quantity: VariedQuantity {
            parameter,
            owner,
            kind,
            distribution,
            spread: if distribution == DrawDistribution::Gaussian {
                DrawSpread::StandardDeviation(half)
            } else {
                DrawSpread::HalfRange(half)
            },
            percent: tolerance.percent.then_some(width),
            relative: is_factor,
            nominal: base,
        },
        value: base + base * relative + absolute,
    });
}
