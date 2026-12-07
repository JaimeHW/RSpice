//! Binding a symbol to a netlist device.
//!
//! Maps the symbol's pins onto the device's terminals in the order the
//! netlist line requires. The order is explicit because a SPICE card is
//! positional and a mismatched pin order is silently wrong.

use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SymbolNetlistBinding {
    pub device_prefix: String,
    pub model: Option<SymbolModelReference>,
    pub template: String,
    pub parameter_order: Vec<String>,
}

impl SymbolNetlistBinding {
    pub fn is_executable(&self) -> bool {
        !self.device_prefix.is_empty() && !self.template.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportedGraphicFormat {
    LtspiceAsy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportedPinAnchor {
    pub name: String,
    pub spice_order: usize,
    pub position: Point,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportedGraphicSource {
    pub format: ImportedGraphicFormat,
    pub source_name: String,
    pub source: String,
    pub primitive_count: usize,
    /// Validated, renderer-native geometry. Electrical pins are intentionally
    /// not derived from these shapes.
    pub shapes: Vec<SymbolShape>,
    pub pin_anchors: Vec<ImportedPinAnchor>,
    pub attributes: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelBoundSymbolDefinition {
    pub schema_version: u32,
    pub identity: SymbolIdentity,
    pub source: SymbolSourceContract,
    pub pins: Vec<SymbolPinDefinition>,
    pub graphic_template: SymbolGraphicTemplate,
    pub parameter_form: SymbolParameterForm,
    pub netlist: SymbolNetlistBinding,
    pub imported_graphic: Option<ImportedGraphicSource>,
}

impl ModelBoundSymbolDefinition {
    pub fn new(
        identity: SymbolIdentity,
        source: SymbolSourceContract,
        pins: Vec<SymbolPinDefinition>,
        graphic_template: SymbolGraphicTemplate,
        parameter_form: SymbolParameterForm,
        netlist: SymbolNetlistBinding,
    ) -> Self {
        Self {
            schema_version: MODEL_BOUND_SYMBOL_SCHEMA_VERSION,
            identity,
            source,
            pins,
            graphic_template,
            parameter_form,
            netlist,
            imported_graphic: None,
        }
    }

    pub fn validate(&self) -> Result<(), SymbolDefinitionError> {
        if self.schema_version != MODEL_BOUND_SYMBOL_SCHEMA_VERSION {
            return Err(SymbolDefinitionError::UnsupportedSchema(
                self.schema_version,
            ));
        }
        validate_identity(&self.identity)?;
        validate_pins(&self.pins)?;
        self.parameter_form.validate()?;

        validate_source(&self.source, &self.pins)?;
        validate_netlist(&self.netlist, &self.source, &self.parameter_form)?;
        if let Some(imported) = &self.imported_graphic {
            validate_imported_graphic(imported)?;
            validate_import_pin_anchors(self)?;
        }
        Ok(())
    }

    pub fn from_json_bytes(bytes: &[u8], source_name: &str) -> Result<Self, SymbolDefinitionError> {
        if bytes.len() > MAX_DEFINITION_BYTES {
            return Err(SymbolDefinitionError::Import(format!(
                "{source_name}: definition exceeds the {MAX_DEFINITION_BYTES}-byte limit"
            )));
        }
        let definition = serde_json::from_slice::<Self>(bytes).map_err(|error| {
            SymbolDefinitionError::Import(format!("{source_name}: invalid symbol JSON: {error}"))
        })?;
        definition.validate()?;
        Ok(definition)
    }

    pub fn validation_digest(&self) -> Result<String, SymbolDefinitionError> {
        let canonical = serde_json::to_vec(self)
            .map_err(|error| SymbolDefinitionError::Serialization(error.to_string()))?;
        Ok(stable_digest(&canonical))
    }
}

fn stable_digest(bytes: &[u8]) -> String {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("fnv1a64:{hash:016x}")
}
