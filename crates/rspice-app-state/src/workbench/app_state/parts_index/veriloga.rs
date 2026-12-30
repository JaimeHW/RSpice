//! The Verilog-A models RSpice is built with, as parts of the RSpice
//! library. A compact model is placed as an instance of the device compiled
//! from its source, so no card names it and a run looks it up in no file. A
//! behavioral module is placed as the functional part it is.

use rspice_model_library::lookup::NamedAs;

use crate::state::part_placement::PartPlacement;
use crate::state::{generated_veriloga_devices, generated_veriloga_library_binding};
use crate::veriloga_library::{
    BUILTIN_VERILOGA_MODELS, BuiltinVerilogAClass, BuiltinVerilogAModel, builtin_veriloga_model,
};

use super::users::BuiltInPlacements;
use super::{DeviceClass, PartForm, PartRow, RSPICE_LIBRARY, SourceKey};

/// Every Verilog-A model RSpice is built with, each with its placements in
/// `placed`, in the order the models library shows them. A module's name that
/// a model file defines too is that file's in a run where `runs` says so.
pub(super) fn parts(
    placed: &BuiltInPlacements,
    runs: &dyn Fn(NamedAs, &str) -> bool,
) -> impl Iterator<Item = PartRow> {
    BUILTIN_VERILOGA_MODELS.iter().map(|model| {
        let functional = model.functional_part();
        let users = match functional {
            Some(_) => &placed.functional,
            None => &placed.veriloga,
        };
        PartRow {
            key: format!("rspice\u{1f}veriloga\u{1f}{}", model.registry_name),
            name: model.name.to_owned(),
            card: model.registry_name.to_owned(),
            bins: 1,
            library: None,
            source: SourceKey::RSpiceLibrary,
            source_name: RSPICE_LIBRARY.to_owned(),
            form: PartForm::VerilogA,
            class: DeviceClass::VerilogA,
            kind: format!("{} (Verilog-A)", model.summary),
            description: match model.version {
                Some(version) => format!("Revision {version}, module {}", model.module),
                None => format!("Module {}", model.module),
            },
            section: None,
            path: None,
            site: None,
            line: None,
            text: None,
            comments: String::new(),
            also_in: Vec::new(),
            runs: functional.is_none() || runs(NamedAs::Subcircuit, model.registry_name),
            read: true,
            used_by: users.get(model.registry_name).cloned().unwrap_or_default(),
            datasheet: Default::default(),
            ratings: Vec::new(),
            keywords: functional.map_or_else(|| keywords(model.class), |part| part.keywords),
            functional,
            older: Vec::new(),
            in_folder: None,
            record: None,
            helper: false,
        }
    })
}

/// The words a reader may call the models of a class.
const fn keywords(class: BuiltinVerilogAClass) -> &'static [&'static str] {
    match class {
        BuiltinVerilogAClass::Mosfet => &["verilog-a", "compact model", "mosfet", "cmos"],
        BuiltinVerilogAClass::MultiGate => &[
            "verilog-a",
            "compact model",
            "mosfet",
            "finfet",
            "multi-gate fet",
        ],
        BuiltinVerilogAClass::Soi => &["verilog-a", "compact model", "mosfet", "soi"],
        BuiltinVerilogAClass::HighVoltage => &["verilog-a", "compact model", "mosfet", "ldmos"],
        BuiltinVerilogAClass::Bipolar => &["verilog-a", "compact model", "bjt", "hbt", "bipolar"],
        BuiltinVerilogAClass::Hemt => &["verilog-a", "compact model", "hemt", "gan", "fet"],
        BuiltinVerilogAClass::DiodeEsd => &["verilog-a", "compact model", "diode", "esd"],
        BuiltinVerilogAClass::Passive => &["verilog-a", "compact model", "passive"],
        BuiltinVerilogAClass::Behavioral => &["verilog-a", "behavioral"],
    }
}

/// What placing `model`, a compact model, puts on the sheet, or why this
/// build cannot place it.
pub(super) fn placement(model: &BuiltinVerilogAModel) -> Result<PartPlacement, String> {
    let device = generated_veriloga_devices()
        .iter()
        .find(|device| device.model_name == model.registry_name)
        .ok_or_else(|| {
            "This build of RSpice was made without its Verilog-A models, so none of them can be \
             placed or run."
                .to_owned()
        })?;
    generated_veriloga_library_binding(device)
        .map(|binding| PartPlacement::CellInstance(Box::new(binding)))
}

impl PartRow {
    /// The Verilog-A model the part is, for one RSpice is built with.
    #[must_use]
    pub fn built_in_veriloga(&self) -> Option<&'static BuiltinVerilogAModel> {
        (self.form == PartForm::VerilogA && self.source == SourceKey::RSpiceLibrary)
            .then(|| builtin_veriloga_model(&self.card))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::app_state::model::Model;
    use crate::workbench::app_state::parts_index::PartQuery;

    /// A model is found first by the name the list gives it, and by the one
    /// a deck or its source does.
    #[test]
    fn a_veriloga_model_is_found_by_its_name_and_its_modules() {
        let index = Model::session_start().parts_index();
        for model in BUILTIN_VERILOGA_MODELS {
            for typed in [model.name, model.registry_name] {
                let found = index.find(&SourceKey::All, &PartQuery::new(typed), |_| true);
                let first = found.first().and_then(|found| index.at(found.place));
                assert_eq!(
                    first.map(|part| part.card.as_str()),
                    Some(model.registry_name),
                    "{typed:?}"
                );
            }
        }
    }
}
