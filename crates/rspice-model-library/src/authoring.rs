//! Project-authored device models.
//!
//! Models a project defines itself rather than inheriting from a PDK. They
//! carry their own revision so a design can name the exact model text it was
//! simulated against.

use std::collections::{BTreeMap, BTreeSet};

use super::{
    DeviceModel, FiniteF64, ModelDefinitionMetadata, ParameterDefinition, ParameterSource,
    ParameterValue,
};

/// Complete editable definition for one project-owned SPICE `.model` card.
///
/// This is a transaction input, not a second persisted model database. The
/// manager renders it to canonical source, reparses that source through the
/// core parser, and publishes the bytes and browse projection atomically.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectModelDefinition {
    pub name: String,
    pub spice_type: String,
    pub description: String,
    pub numeric_parameters: BTreeMap<String, f64>,
    pub string_parameters: BTreeMap<String, String>,
    /// The card as the engineer typed it. When given, it is the card's
    /// source, written as typed, once it reads back as exactly this
    /// definition; else the card is rendered from the parameters. Its
    /// revision keeps it in the model's metadata.
    pub source_text: Option<String>,
}

impl ProjectModelDefinition {
    /// Reconcile typed parameter metadata while preserving existing schema annotations.
    /// Invalid base definitions are rejected.
    pub fn reconcile_metadata(
        &self,
        previous: Option<&ModelDefinitionMetadata>,
    ) -> Result<ModelDefinitionMetadata, String> {
        self.validate()?;
        let mut metadata = previous.cloned().unwrap_or_default();
        let previous_parameters = metadata.parameters;
        let numbers = self.numeric_parameters.iter().map(|(name, value)| {
            let value =
                FiniteF64::new(*value).expect("project definitions reject non-finite values");
            (name, ParameterValue::Numeric(value))
        });
        let words = self
            .string_parameters
            .iter()
            .map(|(name, value)| (name, ParameterValue::String(value.clone())));
        let mut parameters = numbers
            .chain(words)
            .map(|(name, value)| {
                let held = previous_parameters
                    .iter()
                    .find(|parameter| parameter.name.eq_ignore_ascii_case(name));
                let kind = value.data_type();
                match held {
                    Some(held) if held.data_type == kind => ParameterDefinition {
                        name: name.clone(),
                        value,
                        ..held.clone()
                    },
                    // A number that is now an expression, or the other way
                    // round, keeps what says what the parameter is.
                    _ => ParameterDefinition {
                        name: name.clone(),
                        data_type: kind,
                        value,
                        unit: held.and_then(|held| held.unit.clone()),
                        bounds: None,
                        source: ParameterSource::Declared {
                            source: "project model source".to_owned(),
                        },
                        description: held.map_or_else(
                            || format!("Project-owned {name} model parameter"),
                            |held| held.description.clone(),
                        ),
                    },
                }
            })
            .collect::<Vec<_>>();
        parameters.sort_by(|left, right| {
            left.name
                .to_ascii_lowercase()
                .cmp(&right.name.to_ascii_lowercase())
                .then_with(|| left.name.cmp(&right.name))
        });
        metadata.parameters = parameters;
        // The card is written as this definition is typed, or rendered when
        // it is not or the typed card does not read back as it: never as an
        // earlier revision was typed.
        metadata.source_text = self.typed_source().map(str::to_owned);
        metadata
            .validate()
            .map_err(|error| format!("Project model metadata is invalid: {error}"))?;
        Ok(metadata)
    }

    #[must_use]
    pub fn from_device_model(model: &DeviceModel) -> Self {
        Self {
            name: model.name.clone(),
            // The card's own token when it kept one, and otherwise the token
            // its family declares — never a rendering of the family's label.
            // Uppercasing the display name produced `RESISTOR` where SPICE
            // wants `R`, and would have gone on to produce `NJFET` where it
            // wants `NJF`. A family with no card token at all leaves this
            // empty, which `validate` refuses by name rather than authoring a
            // `.model X OTHER` nothing can execute.
            spice_type: model
                .spice_type
                .clone()
                .or_else(|| model.model_type.spice_token().map(str::to_owned))
                .unwrap_or_default(),
            description: model.description.clone(),
            numeric_parameters: model
                .parameters
                .iter()
                .map(|(name, value)| (name.clone(), *value))
                .collect(),
            string_parameters: model
                .string_parameters
                .iter()
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect(),
            source_text: None,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        validate_identifier("model name", &self.name, false)?;
        validate_identifier("model type", &self.spice_type, true)?;
        if self.description.chars().any(|character| character == '\0') {
            return Err("Model description contains a NUL character".to_owned());
        }

        let typed = self.typed_source().is_some();
        let mut canonical_names = BTreeSet::new();
        for (name, value) in &self.numeric_parameters {
            validate_parameter_name(name)?;
            let canonical = name.to_ascii_lowercase();
            if !canonical_names.insert(canonical) {
                return Err(format!(
                    "Model parameter '{name}' is declared more than once (parameter names are case-insensitive)"
                ));
            }
            if !value.is_finite() {
                return Err(format!(
                    "Model parameter '{name}' must be finite, got {value}"
                ));
            }
        }
        for (name, value) in &self.string_parameters {
            validate_parameter_name(name)?;
            let canonical = name.to_ascii_lowercase();
            if !canonical_names.insert(canonical) {
                return Err(format!(
                    "Model parameter '{name}' is declared more than once (parameter names are case-insensitive)"
                ));
            }
            // A card kept as it is typed writes its values itself, as any the
            // library reads. One written from its parameters has no quotes or
            // braces of its own to hold more than a word.
            if !typed
                && (value.is_empty()
                    || value.chars().any(|character| {
                        character.is_whitespace()
                            || character.is_control()
                            || matches!(character, '(' | ')' | '=')
                    }))
            {
                return Err(format!(
                    "String model parameter '{name}' must be one non-empty SPICE token without whitespace, parentheses, or '='"
                ));
            }
        }
        Ok(())
    }

    pub fn canonical_source(&self) -> Result<String, String> {
        self.validate()?;
        let mut source = String::new();
        for line in self
            .description
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
        {
            source.push_str("* ");
            source.push_str(line);
            source.push('\n');
        }
        if let Some(typed) = self.typed_source() {
            source.push_str(typed.trim());
            source.push('\n');
            return Ok(source);
        }
        source.push_str(".model ");
        source.push_str(&self.name);
        source.push(' ');
        source.push_str(&self.spice_type.to_ascii_uppercase());
        if self.numeric_parameters.is_empty() && self.string_parameters.is_empty() {
            source.push('\n');
            return Ok(source);
        }
        source.push_str(" (");
        for (name, value) in &self.numeric_parameters {
            source.push(' ');
            source.push_str(&name.to_ascii_uppercase());
            source.push('=');
            source.push_str(&card_number(*value));
        }
        for (name, value) in &self.string_parameters {
            source.push(' ');
            source.push_str(&name.to_ascii_uppercase());
            source.push_str("=\"");
            for character in value.chars() {
                if matches!(character, '\\' | '"') {
                    source.push('\\');
                }
                source.push(character);
            }
            source.push('"');
        }
        source.push_str(" )\n");
        Ok(source)
    }
}

/// A parameter value as a card writes it: plain where that reads at a
/// glance, else in exponent form (3e-14, not 0.00000000000003), and always
/// the shortest text that reads back as the same number.
fn card_number(value: f64) -> String {
    let magnitude = value.abs();
    if value == 0.0 || (1e-3..1e15).contains(&magnitude) {
        value.to_string()
    } else {
        format!("{value:e}")
    }
}

impl ProjectModelDefinition {
    /// The card as typed, when it reads back as exactly this definition: a
    /// card that does not (its parameters read some other way, or edited
    /// since) is rendered from the parameters, never refused.
    fn typed_source(&self) -> Option<&str> {
        self.source_text
            .as_deref()
            .filter(|typed| self.reads_back_as_typed(typed).is_ok())
    }

    /// Refuse a typed card that does not read back as exactly this
    /// definition: one top-level `.model` card of its name and type, with its
    /// parameters and their values, to the bit.
    fn reads_back_as_typed(&self, typed: &str) -> Result<(), String> {
        let parsed = rspice_core_netlist::library::LibParser::new("/").parse_string(typed);
        if let Some(error) = parsed.errors.first() {
            return Err(format!("The typed card does not read: {error}"));
        }
        let [card] = parsed.top_level_models.as_slice() else {
            return Err("The typed card must be one model card and nothing else".to_owned());
        };
        if parsed.model_count() != 1 || parsed.subcircuit_count() != 0 {
            return Err("The typed card must be one model card and nothing else".to_owned());
        }
        let same_type = rspice_core_netlist::library::ModelType::from_spice_type(&self.spice_type)
            == card.model_type;
        let same_numbers = card.parameters.len() == self.numeric_parameters.len()
            && self.numeric_parameters.iter().all(|(name, value)| {
                card.parameters
                    .get(&name.to_ascii_lowercase())
                    .is_some_and(|typed| typed.to_bits() == value.to_bits())
            });
        let same_words = card.string_params.len() == self.string_parameters.len()
            && self.string_parameters.iter().all(|(name, value)| {
                card.string_params.get(&name.to_ascii_lowercase()) == Some(value)
            });
        if card.name != self.name || !same_type || !same_numbers || !same_words {
            return Err(format!(
                "The typed card does not read back as model '{}'",
                self.name
            ));
        }
        Ok(())
    }
}

fn validate_identifier(label: &str, value: &str, require_alpha_first: bool) -> Result<(), String> {
    if value.is_empty() || value.trim() != value {
        return Err(format!(
            "{label} must not be empty or contain outer whitespace"
        ));
    }
    let mut characters = value.chars();
    let first = characters.next().expect("non-empty identifier");
    if !(first.is_ascii_alphabetic()
        || first == '_'
        || (!require_alpha_first && first.is_ascii_digit()))
        || !characters.all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '.' | '$' | '-')
        })
    {
        return Err(format!("{label} '{value}' is not a safe SPICE identifier"));
    }
    Ok(())
}

fn validate_parameter_name(value: &str) -> Result<(), String> {
    validate_identifier("model parameter", value, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ParameterDataType;

    #[test]
    fn metadata_reconciliation_rejects_nonfinite_catalog_parameters() {
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let definition = ProjectModelDefinition {
                name: "nch".to_owned(),
                spice_type: "NMOS".to_owned(),
                description: String::new(),
                numeric_parameters: BTreeMap::from([("vth0".to_owned(), value)]),
                string_parameters: BTreeMap::new(),
                source_text: None,
            };
            assert!(
                definition
                    .reconcile_metadata(None)
                    .expect_err("invalid catalog values must fail without panicking")
                    .contains("must be finite")
            );
        }
    }

    #[test]
    fn canonical_source_is_deterministic_and_rejects_case_collisions() {
        let mut definition = ProjectModelDefinition {
            name: "nch_owned".to_owned(),
            spice_type: "nmos".to_owned(),
            description: "Project model".to_owned(),
            numeric_parameters: BTreeMap::from([
                ("vth0".to_owned(), 0.48),
                ("level".to_owned(), 1.0),
            ]),
            string_parameters: BTreeMap::from([("version_tag".to_owned(), "r1".to_owned())]),
            source_text: None,
        };
        assert_eq!(
            definition.canonical_source().expect("valid source"),
            "* Project model\n.model nch_owned NMOS ( LEVEL=1 VTH0=0.48 VERSION_TAG=\"r1\" )\n"
        );

        definition.string_parameters =
            BTreeMap::from([("version_tag".to_owned(), "r\\1".to_owned())]);
        assert_eq!(
            definition.canonical_source().expect("escaped source"),
            "* Project model\n.model nch_owned NMOS ( LEVEL=1 VTH0=0.48 VERSION_TAG=\"r\\\\1\" )\n"
        );

        definition
            .string_parameters
            .insert("VTH0".to_owned(), "duplicate".to_owned());
        assert!(
            definition
                .validate()
                .expect_err("collision")
                .contains("more than once")
        );
    }
    #[test]
    fn a_parameter_changes_between_a_number_and_an_expression() {
        let number = ProjectModelDefinition {
            name: "n1".to_owned(),
            spice_type: "NMOS".to_owned(),
            description: String::new(),
            numeric_parameters: BTreeMap::from([("vto".to_owned(), 0.7)]),
            string_parameters: BTreeMap::new(),
            source_text: Some(".model n1 NMOS(vto=0.7)".to_owned()),
        };
        let expression = ProjectModelDefinition {
            numeric_parameters: BTreeMap::new(),
            string_parameters: BTreeMap::from([("vto".to_owned(), "{vt}".to_owned())]),
            source_text: Some(".model n1 NMOS(vto={vt})".to_owned()),
            ..number.clone()
        };
        let mut held = number.reconcile_metadata(None).expect("metadata");
        held.parameters[0].description = "Threshold voltage".to_owned();
        held.parameters[0].unit = Some("V".to_owned());
        for definition in [&expression, &number] {
            held = definition
                .reconcile_metadata(Some(&held))
                .expect("the kind of a value may change");
            assert_eq!(held.parameters.len(), 1);
            assert_eq!(held.parameters[0].description, "Threshold voltage");
            assert_eq!(held.parameters[0].unit.as_deref(), Some("V"));
        }
        assert_eq!(held.parameters[0].data_type, ParameterDataType::Numeric);
    }

    #[test]
    fn a_card_kept_as_typed_holds_every_value_the_library_reads() {
        let text = ".model n1 NMOS(vto={bf0*(1 + tol)} u0='0.7 + dvt' mfg=\"\" tag=\" two words\")";
        let mut definition = ProjectModelDefinition {
            name: "n1".to_owned(),
            spice_type: "NMOS".to_owned(),
            description: String::new(),
            numeric_parameters: BTreeMap::new(),
            string_parameters: [
                ("vto", "{bf0*(1 + tol)}"),
                ("u0", "0.7 + dvt"),
                ("mfg", ""),
                ("tag", " two words"),
            ]
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .into(),
            source_text: Some(text.to_owned()),
        };
        definition.reconcile_metadata(None).expect("metadata");
        assert_eq!(
            definition.canonical_source().expect("typed source"),
            format!("{text}\n")
        );
        // Written from its parameters, the card has no quotes for them.
        definition.source_text = None;
        assert!(definition.canonical_source().is_err());
    }

    #[test]
    fn a_typed_card_is_written_as_typed_and_one_that_reads_otherwise_is_rendered() {
        let mut definition = ProjectModelDefinition {
            name: "dsnub".to_owned(),
            spice_type: "D".to_owned(),
            description: String::new(),
            numeric_parameters: BTreeMap::from([("cjo".to_owned(), 2e-14)]),
            string_parameters: BTreeMap::new(),
            source_text: Some(".model dsnub D(cjo=2e-14)".to_owned()),
        };
        assert_eq!(
            definition.canonical_source().expect("typed source"),
            ".model dsnub D(cjo=2e-14)\n"
        );
        assert!(
            definition
                .reconcile_metadata(None)
                .expect("metadata")
                .source_text
                .is_some()
        );

        // Edited since it was typed: rendered, and the stale text is not kept.
        definition
            .numeric_parameters
            .insert("cjo".to_owned(), 3e-14);
        assert_eq!(
            definition.canonical_source().expect("rendered source"),
            ".model dsnub D ( CJO=3e-14 )\n"
        );
        for (value, text) in [
            (0.48, "0.48"),
            (1.0, "1"),
            (1e-3, "0.001"),
            (2.5e-4, "2.5e-4"),
            (1e15, "1e15"),
        ] {
            assert_eq!(card_number(value), text);
            assert_eq!(text.parse::<f64>().expect("reads back"), value);
        }
        assert_eq!(
            definition
                .reconcile_metadata(None)
                .expect("metadata")
                .source_text,
            None
        );
    }
}
