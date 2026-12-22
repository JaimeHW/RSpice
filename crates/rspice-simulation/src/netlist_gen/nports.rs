//! An S-parameter block's cards: the `S` line of one whose ports share their
//! return, or the `YLIN` line of one with a return per port, and the model
//! card that names its Touchstone file.

use rspice_design::schematic::component::LibraryCellInstance;
use rspice_design::schematic::nport_catalog::{
    FileFolder, NPortForm, PAIRS_KEYWORD, missing_file, nport_settings, nport_value, setting,
    validate_nport_binding,
};
use rspice_design::stimulus_library::definition::StoredDataFile;

use super::source_tables::FilePlace;
use super::*;

impl NetlistGenerator<'_> {
    /// `S<name> 1 .. N Ref <model>`, or `YLIN S<name> 1+ 1- .. N+ N- <model>`,
    /// with the settings that take a number or an expression after it; and
    /// `.MODEL <model> S|LIN TSTONEFILE=<file>` with those that take a word.
    /// `None`, with the reason in the errors, when the block cannot be
    /// written.
    pub(super) fn generate_nport_instance(
        &mut self,
        component: &Component,
        binding: &LibraryCellInstance,
        node_names: &[String],
        instance_name: &str,
    ) -> Option<String> {
        match self.nport_cards(component, binding, node_names, instance_name) {
            Ok((line, model_name, card)) => {
                self.models.insert(model_name, card);
                Some(line)
            }
            Err(reason) => {
                self.refuse(component, format!("{}: {reason}", component.name));
                None
            }
        }
    }

    fn nport_cards(
        &self,
        component: &Component,
        binding: &LibraryCellInstance,
        node_names: &[String],
        instance_name: &str,
    ) -> Result<(String, String, String), String> {
        let shape = validate_nport_binding(binding)?;
        if node_names.len() != binding.terminal_order.len() {
            return Err(format!(
                "it has {} nodes for its {} pins.",
                node_names.len(),
                binding.terminal_order.len()
            ));
        }
        let params = rspice_design::parameters::parse_params_string(&component.params);
        let stored = nport_value(&params, setting::FILE);
        let path = self.touchstone_path(&stored)?;
        let model_name = format!("{}_model", instance_name.to_ascii_lowercase());
        let (keyword, model_type) = if shape.separate_returns {
            (format!("{PAIRS_KEYWORD} "), "LIN")
        } else {
            (String::new(), "S")
        };
        let mut line = format!(
            "{keyword}{instance_name} {} {model_name}",
            node_names.join(" ")
        );
        let mut card = format!(
            ".MODEL {model_name} {model_type} TSTONEFILE={}",
            Self::quote_path_for_netlist(&path)
        );
        for row in nport_settings() {
            let value = nport_value(&params, row.name);
            if value == row.default_value() {
                continue;
            }
            match row.form {
                NPortForm::File => {}
                NPortForm::Choice(labels) => {
                    let Some((_, word)) = labels.iter().find(|(label, _)| *label == value) else {
                        return Err(format!("'{value}' is not a choice of {}.", row.label));
                    };
                    if !word.is_empty() {
                        card.push_str(&format!(" {}={word}", row.name));
                    }
                }
                NPortForm::Switch => {
                    if matches!(value.to_ascii_lowercase().as_str(), "false" | "0" | "no") {
                        card.push_str(&format!(" {}=no", row.name));
                    }
                }
                NPortForm::Number { .. } if row.name == setting::FIT_TOLERANCE => {
                    line.push_str(&format!(" relerr={}", share_of_percent(&value)));
                }
                NPortForm::Number { .. } => {
                    line.push_str(&format!(" {}={}", row.name, written_number(&value)));
                }
            }
        }
        if let Some(unknown) = params
            .keys()
            .find(|key| rspice_design::schematic::nport_catalog::nport_setting(key).is_none())
        {
            return Err(format!("it has no setting called '{unknown}'."));
        }
        Ok((line, model_name, card))
    }

    /// The file a block's stored Touchstone reference is read from: the
    /// project's model file of that name, from its own copy or where it is
    /// linked, else the file the reference names, a relative one from the
    /// project's folder, or from beside a sheet that is a file of its own.
    fn touchstone_path(&self, stored: &str) -> Result<String, String> {
        if stored.is_empty() {
            return Err("it has no Touchstone file. Choose one in its properties.".to_owned());
        }
        let source = &self.source_data;
        if let Some(library) = source
            .model_files
            .and_then(|catalog| catalog.touchstone_file(stored))
        {
            if library.source_authority.uses_retained_bytes()
                && let Some(bytes) = library.root_bytes()
            {
                let copy = StoredDataFile::new(stored, bytes.to_vec());
                return match source.files.route_retaining("", None, Some(&copy)) {
                    (TableRoute::Retained(path), _) => Ok(path),
                    (_, failure) => Err(format!(
                        "the project's copy of '{stored}' cannot be read{}.",
                        failure
                            .map(|failure| format!(": {failure}"))
                            .unwrap_or_default()
                    )),
                };
            }
            if let Some(path) = &library.root_path {
                return Ok(path.to_string_lossy().into_owned());
            }
        }
        let (route, _) = source.files.route_retaining(stored, source.data_root, None);
        let path = route.path().to_owned();
        let reads_named_files = source.files.reads_named_files();
        let named = match source.place_of(&path) {
            FilePlace::At(named) => named,
            FilePlace::AsNamed if reads_named_files => return Ok(path),
            FilePlace::AsNamed => path.clone(),
            FilePlace::NotYetSaved => return Err(missing_file(stored, FileFolder::NotYetSaved)),
        };
        match source.files.is_file(&named) {
            Ok(true) => Ok(path),
            _ if reads_named_files => Err(missing_file(stored, FileFolder::Saved)),
            _ => Err(missing_file(stored, FileFolder::Nowhere)),
        }
    }
}

/// A number or a parameter's name as a card takes it, and anything else as
/// an expression in braces.
fn written_number(value: &str) -> String {
    let plain = value.starts_with('{')
        || value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_'))
        || rspice_vocabulary::quantity::parse_engineering_value(value).is_ok();
    if plain {
        value.to_owned()
    } else {
        format!("{{{value}}}")
    }
}

/// A percentage as the share the engine takes.
fn share_of_percent(value: &str) -> String {
    match rspice_vocabulary::quantity::parse_engineering_value(value) {
        Ok(percent) => format!("{}", percent / 100.0),
        Err(_) => {
            let expression = value
                .strip_prefix('{')
                .and_then(|inner| inner.strip_suffix('}'))
                .unwrap_or(value);
            format!("{{({expression})/100}}")
        }
    }
}
