//! Parts placed with a compact model as another version of RSpice had it.
//!
//! A placement keeps the identity of the model it was placed with, so that a
//! changed model is never taken for the old one without a word. Such a part
//! takes the model of the same name this version has: on opening, where that
//! has every pin and every parameter the part uses, and by Update instance
//! interface where it has not.

use std::collections::BTreeMap;

use rspice_vocabulary::natural_order::natural_cmp;

use super::{builtin_veriloga_model, current_binding, validate_generated_veriloga_binding};
use crate::schematic::component::{Component, LibraryCellInstance};
use crate::schematic::document::SchematicDocument;
use crate::schematic::interface_repair::same_terminal_contract;

/// A part bound to the model of this version.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelUpdate {
    pub part: Component,
    /// The parameters the part set that the model does not have, which are
    /// taken off it.
    pub lost_parameters: Vec<String>,
    /// Whether the model has the pins the part was placed with.
    pub same_pins: bool,
}

/// What brings `part` to this version's model; None for a part that has it,
/// or that places no compact model. Refused when this version has none of
/// that name.
pub fn model_update(part: &Component) -> Option<Result<ModelUpdate, String>> {
    let placed = part.library_cell.as_ref()?;
    let contract = placed.generated_veriloga.as_ref()?;
    if validate_generated_veriloga_binding(placed).is_ok() {
        return None;
    }
    let update = match current_binding(&contract.model_name) {
        Some(Ok(current)) => bound_to(part, placed, current),
        Some(Err(refusal)) => Err(refusal.clone()),
        None => Err(gone(&contract.model_name)),
    };
    Some(update)
}

/// `part`, which `placed` binds, bound by `current` instead.
fn bound_to(
    part: &Component,
    placed: &LibraryCellInstance,
    current: &LibraryCellInstance,
) -> Result<ModelUpdate, String> {
    let mut update = ModelUpdate {
        part: part.clone(),
        lost_parameters: Vec::new(),
        same_pins: same_terminal_contract(&placed.terminal_order, &current.terminal_order)
            && placed.terminal_dirs == current.terminal_dirs,
    };
    for name in crate::parameters::parse_params_string(&part.params).into_keys() {
        let known = |known: &String| known.eq_ignore_ascii_case(&name);
        if !current.parameter_order.iter().any(known) {
            update.part.params =
                crate::parameters::set_parameter_value(&update.part.params, &name, "")?;
            update.lost_parameters.push(name);
        }
    }
    (update.lost_parameters).sort_by(|one, other| natural_cmp(one, other));
    update.part.library_cell = Some(current.clone());
    Ok(update)
}

/// The name a reader knows the compact model `model` by.
pub(super) fn shown(model: &str) -> &str {
    builtin_veriloga_model(model).map_or(model, |model| model.name)
}

/// What is said of a model this version does not have.
pub(super) fn gone(model: &str) -> String {
    format!("This version of RSpice has no {} model.", shown(model))
}

/// Give every part of `document` this version's model where that has every
/// pin and parameter the part uses. Returns the names of the parts that took
/// one, by model.
pub fn take_current_models(document: &mut SchematicDocument) -> BTreeMap<String, Vec<String>> {
    let mut taken = BTreeMap::<String, Vec<String>>::new();
    for part in &mut document.components {
        let Some(Ok(update)) = model_update(part) else {
            continue;
        };
        if !update.same_pins || !update.lost_parameters.is_empty() {
            continue;
        }
        *part = update.part;
        let model = part
            .library_cell
            .as_ref()
            .map(|binding| binding.master_name());
        taken
            .entry(model.unwrap_or_default().to_owned())
            .or_default()
            .push(part.name.clone());
    }
    taken
}

/// What an opened project says of the parts of one `model` that took it, each
/// name once although two cells may have a part of that name.
pub fn taken_line(model: &str, parts: &mut Vec<String>) -> String {
    parts.sort_by(|one, other| natural_cmp(one, other));
    parts.dedup();
    format!(
        "The {model} model has changed since this project was saved. {} {} the new one, so \
         results can differ from before.",
        few(parts),
        if parts.len() == 1 { "runs" } else { "run" },
    )
}

/// Why the parts of `document` that are still placed with a model as another
/// version had it cannot run: one line for each model, with the parts and
/// what this version's model does not have.
pub fn older_model_refusals(document: &SchematicDocument) -> BTreeMap<String, String> {
    #[derive(Default)]
    struct Older {
        parts: Vec<String>,
        lost: Vec<String>,
        other_pins: bool,
        refused: Option<String>,
    }
    let mut older = BTreeMap::<&str, Older>::new();
    for part in &document.components {
        let Some(update) = model_update(part) else {
            continue;
        };
        let contract = part.library_cell.as_ref();
        let Some(contract) = contract.and_then(|cell| cell.generated_veriloga.as_ref()) else {
            continue;
        };
        let older = older.entry(&contract.model_name).or_default();
        older.parts.push(part.name.clone());
        match update {
            Ok(update) => {
                older.other_pins |= !update.same_pins;
                for name in update.lost_parameters {
                    if !older.lost.contains(&name) {
                        older.lost.push(name);
                    }
                }
            }
            Err(refusal) => older.refused = Some(refusal),
        }
    }
    let line = |model: &str, mut older: Older| {
        for names in [&mut older.parts, &mut older.lost] {
            names.sort_by(|one, other| natural_cmp(one, other));
        }
        let parts = few(&older.parts);
        let one = older.parts.len() == 1;
        if let Some(refusal) = older.refused {
            let them = if one { "it" } else { "them" };
            return format!("{parts} cannot run. {refusal} Replace {them} with another part.");
        }
        let mut lacks = Vec::new();
        if older.other_pins {
            lacks.push("has other pins".to_owned());
        }
        if !older.lost.is_empty() {
            let parameters = if older.lost.len() == 1 {
                "parameter"
            } else {
                "parameters"
            };
            lacks.push(format!("has no {parameters} {}", few(&older.lost)));
        }
        if lacks.is_empty() {
            lacks.push("differs from it".to_owned());
        }
        let run = if one {
            format!("Select {parts} and run Update instance interface")
        } else {
            "Run Update all instances".to_owned()
        };
        format!(
            "{parts} {} placed with the {} model of another version of RSpice. The one of this \
             version {}. {run}.",
            if one { "was" } else { "were" },
            shown(model),
            lacks.join(" and "),
        )
    };
    older
        .into_iter()
        .map(|(model, older)| (model.to_owned(), line(model, older)))
        .collect()
}

/// The first few of `names`, and how many more there are.
fn few(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [first, second] => format!("{first} and {second}"),
        [first, second, third] => format!("{first}, {second} and {third}"),
        [first, second, rest @ ..] => format!("{first}, {second} and {} more", rest.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::component_type::ComponentType;
    use rspice_design_model::Point;
    use rspice_design_model::port::{PortDirection, PortSpec};

    fn binding(pins: &[&str], parameters: &[&str]) -> LibraryCellInstance {
        let mut binding = LibraryCellInstance::new("rspice", "dut", "veriloga-generated");
        let ports = pins.iter().map(|name| PortSpec {
            name: (*name).to_owned(),
            direction: PortDirection::InOut,
        });
        binding.bind_interface(&ports.collect::<Vec<_>>());
        binding.parameter_order = parameters.iter().map(|name| (*name).to_owned()).collect();
        binding
    }

    /// A part keeps the values it set of parameters the changed model still
    /// has. Those it has no more are taken off and named, and so is said when
    /// the pins are others.
    #[test]
    fn a_part_brought_to_a_changed_model_keeps_what_the_model_still_has() {
        let placed = binding(&["a", "b"], &["r", "tc1", "old"]);
        let mut part = Component::new(1, ComponentType::CellInstance, Point::origin())
            .with_library_cell(placed.clone());
        part.params = "R=2k tc1=3m".to_owned();
        let current = binding(&["a", "b"], &["r", "tc1", "tc2"]);
        let update = bound_to(&part, &placed, &current).expect("it takes the model");
        assert!(update.same_pins && update.lost_parameters.is_empty());
        assert_eq!(update.part.params, part.params);
        assert_eq!(update.part.library_cell.as_ref(), Some(&current));

        part.params = "R=2k old=1".to_owned();
        let current = binding(&["a", "b", "sub"], &["r"]);
        let update = bound_to(&part, &placed, &current).expect("it takes the model");
        assert!(!update.same_pins);
        assert_eq!(update.lost_parameters, ["old"]);
        assert_eq!(update.part.params, "R=2k");
    }
}

#[cfg(all(test, feature = "generated-veriloga-catalog"))]
mod catalog_tests {
    use super::super::{generated_veriloga_library_binding, generated_veriloga_model_descriptor};
    use super::*;
    use crate::schematic::component_type::ComponentType;
    use crate::schematic::interface_repair::{part_is_stale, rebind};
    use rspice_design_model::Point;

    /// `name`, placed with the VBIC of a version whose source was another.
    fn older(id: u64, name: &str, params: &str) -> Component {
        let descriptor = generated_veriloga_model_descriptor("vbic13").expect("it ships");
        let mut binding = generated_veriloga_library_binding(descriptor).expect("it binds");
        let contract = binding.generated_veriloga.as_mut().expect("its contract");
        contract.source_identity = "0".repeat(64);
        contract.descriptor_signature = "f".repeat(64);
        let mut part = Component::new(id, ComponentType::CellInstance, Point::origin())
            .with_library_cell(binding);
        part.name = name.to_owned();
        part.params = params.to_owned();
        part
    }

    /// Parts placed with an earlier version's model take this one's on
    /// opening. One that sets a parameter the model has no more is kept as it
    /// is, is named once for its model with the parameter, and takes the
    /// model by the command.
    #[test]
    fn parts_of_a_changed_model_take_it_or_say_what_it_lacks() {
        let mut document = SchematicDocument {
            components: vec![
                older(1, "Q1", ""),
                older(2, "Q2", "gone=1"),
                older(3, "Q3", "gone=2"),
            ],
            ..SchematicDocument::default()
        };
        let mut taken = take_current_models(&mut document);
        assert_eq!(taken.len(), 1);
        let (model, mut parts) = taken.pop_first().expect("one model");
        assert_eq!(parts, ["Q1"]);
        assert!(taken_line(&model, &mut parts).contains("Q1 runs the new one"));
        parts.push("Q1".to_owned());
        let said = taken_line(&model, &mut parts);
        assert!(said.contains(" Q1 runs the new one"), "{said}");
        assert!(model_update(&document.components[0]).is_none());

        let refusals = older_model_refusals(&document);
        assert_eq!(refusals.len(), 1, "one line for the model: {refusals:?}");
        let line = &refusals["vbic13"];
        for said in [
            "Q2 and Q3 were placed",
            "no parameter gone",
            "Update all instances",
        ] {
            assert!(line.contains(said), "{line}");
        }

        assert!(part_is_stale(&document.components[1], &[]));
        let rebound = rebind(&document, 2, &[], |part| {
            part.named_terminal_positions(None)
        })
        .expect("the command gives it the model");
        assert_eq!(rebound.lost_parameters, ["gone"]);
        assert_eq!(rebound.instance.params, "");
        assert!(model_update(&rebound.instance).is_none());
        assert!(!part_is_stale(&rebound.instance, &[]));
    }
}
