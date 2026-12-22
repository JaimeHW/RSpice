//! Typed contract for replacing one placed schematic instance.
//!
//! Replacement retains the placed object's stable identity and placement while
//! changing its primitive or library master.  Connectivity and parameter
//! preservation are reviewed against explicit source and target contracts;
//! callers may supply authored-symbol terminal locations without coupling this
//! domain layer to the application library manager.

use std::fmt;

use super::wire::WireConnection;
use super::{
    component::{Component, LibraryCellInstance},
    component_type::ComponentType,
    rotation::Rotation,
};
use rspice_design_model::{Point, port::PortDirection};

/// One named terminal in an instance replacement contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchematicReplacementTerminal {
    name: String,
    direction: Option<PortDirection>,
    offset: Point,
    aliases: Vec<String>,
}

impl SchematicReplacementTerminal {
    pub fn new(name: impl Into<String>, offset: Point) -> Self {
        Self {
            name: name.into(),
            direction: None,
            offset,
            aliases: Vec::new(),
        }
    }

    pub fn with_direction(mut self, direction: PortDirection) -> Self {
        self.direction = Some(direction);
        self
    }

    pub fn with_aliases(mut self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.aliases = aliases.into_iter().map(Into::into).collect();
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub const fn direction(&self) -> Option<PortDirection> {
        self.direction
    }

    pub const fn offset(&self) -> Point {
        self.offset
    }

    pub fn aliases(&self) -> &[String] {
        &self.aliases
    }
}

/// One target parameter and the source spellings that may map to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchematicReplacementParameter {
    name: String,
    aliases: Vec<String>,
    required: bool,
    default_value: Option<String>,
}

impl SchematicReplacementParameter {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            aliases: Vec::new(),
            required: false,
            default_value: None,
        }
    }

    pub fn with_aliases(mut self, aliases: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.aliases = aliases.into_iter().map(Into::into).collect();
        self
    }

    pub fn required(mut self) -> Self {
        self.required = true;
        self
    }

    pub fn with_default(mut self, value: impl Into<String>) -> Self {
        self.default_value = Some(value.into());
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn aliases(&self) -> &[String] {
        &self.aliases
    }

    pub const fn is_required(&self) -> bool {
        self.required
    }

    pub fn default_value(&self) -> Option<&str> {
        self.default_value.as_deref()
    }
}

/// Source-side compatibility contract captured with the selected instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchematicReplacementSourceSpec {
    terminals: Vec<SchematicReplacementTerminal>,
    parameter_keys: Vec<String>,
}

impl SchematicReplacementSourceSpec {
    pub fn new(
        terminals: Vec<SchematicReplacementTerminal>,
        parameter_keys: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            terminals,
            parameter_keys: parameter_keys.into_iter().map(Into::into).collect(),
        }
    }

    /// Derive the placed component's built-in/generated terminal contract.
    /// Authored symbol users should replace the terminals with [`Self::with_terminals`].
    pub fn from_component(component: &Component) -> Result<Self, SchematicReplacementError> {
        let terminals = default_component_terminals(component);
        let parameter_keys = parse_replacement_parameters_strict(&component.params)?
            .into_keys()
            .collect();
        Ok(Self {
            terminals,
            parameter_keys,
        })
    }

    pub fn with_terminals(mut self, terminals: Vec<SchematicReplacementTerminal>) -> Self {
        self.terminals = terminals;
        self
    }

    pub fn with_parameter_keys(
        mut self,
        parameter_keys: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.parameter_keys = parameter_keys.into_iter().map(Into::into).collect();
        self
    }

    pub fn terminals(&self) -> &[SchematicReplacementTerminal] {
        &self.terminals
    }

    pub fn parameter_keys(&self) -> &[String] {
        &self.parameter_keys
    }
}

/// Self-contained primitive or library-cell replacement target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchematicReplacementTargetSpec {
    kind: ComponentType,
    value: String,
    default_params: String,
    symbol_variant: Option<String>,
    library_cell: Option<LibraryCellInstance>,
    terminals: Vec<SchematicReplacementTerminal>,
    parameters: Vec<SchematicReplacementParameter>,
    pin_choices: Vec<(String, String)>,
}

impl SchematicReplacementTargetSpec {
    /// Built-in primitive target using its canonical generated terminals.
    pub fn primitive(kind: ComponentType) -> Self {
        let component = Component::new(0, kind, Point::origin());
        Self {
            kind,
            value: kind.default_value().to_owned(),
            default_params: String::new(),
            symbol_variant: None,
            library_cell: None,
            terminals: default_component_terminals(&component),
            parameters: Vec::new(),
            pin_choices: Vec::new(),
        }
    }

    /// Hierarchical/library target using the binding's exact interface order.
    pub fn library_cell(binding: LibraryCellInstance) -> Self {
        let component = Component::new(0, ComponentType::CellInstance, Point::origin())
            .with_library_cell(binding.clone());
        Self {
            kind: ComponentType::CellInstance,
            value: binding.cell.clone(),
            default_params: String::new(),
            symbol_variant: None,
            library_cell: Some(binding),
            terminals: default_component_terminals(&component),
            parameters: Vec::new(),
            pin_choices: Vec::new(),
        }
    }

    pub fn with_value(mut self, value: impl Into<String>) -> Self {
        self.value = value.into();
        self
    }

    pub fn with_default_params(mut self, params: impl Into<String>) -> Self {
        self.default_params = params.into();
        self
    }

    pub fn with_symbol_variant(mut self, variant: Option<String>) -> Self {
        self.symbol_variant = variant;
        self
    }

    pub fn with_terminals(mut self, terminals: Vec<SchematicReplacementTerminal>) -> Self {
        self.terminals = terminals;
        self
    }

    pub fn with_parameters(mut self, parameters: Vec<SchematicReplacementParameter>) -> Self {
        self.parameters = parameters;
        self
    }

    /// Which pin of this part each named pin of the old one goes to,
    /// whatever either is called: the old part's pin first.
    pub fn with_pin_choices(mut self, choices: Vec<(String, String)>) -> Self {
        self.pin_choices = choices;
        self
    }

    pub fn pin_choices(&self) -> &[(String, String)] {
        &self.pin_choices
    }

    pub const fn kind(&self) -> ComponentType {
        self.kind
    }

    pub fn value(&self) -> &str {
        &self.value
    }

    pub fn default_params(&self) -> &str {
        &self.default_params
    }

    pub fn symbol_variant(&self) -> Option<&str> {
        self.symbol_variant.as_deref()
    }

    pub fn library_binding(&self) -> Option<&LibraryCellInstance> {
        self.library_cell.as_ref()
    }

    pub fn terminals(&self) -> &[SchematicReplacementTerminal] {
        &self.terminals
    }

    pub fn parameters(&self) -> &[SchematicReplacementParameter] {
        &self.parameters
    }
}

/// Immutable authority for the exact selected component and source contract.
#[derive(Debug, Clone, PartialEq)]
pub struct SchematicReplacementAuthority {
    pub(super) component_id: u64,
    pub(super) topology_version: u64,
    pub(super) source_component: Component,
    pub(super) source_spec: SchematicReplacementSourceSpec,
    /// The type the source drives as: its stimulus's, for a source that
    /// follows one. The drawing's own type can lag it, since a schematic undo
    /// restores the type a follower was drawn with before its stimulus was
    /// retyped.
    pub(super) drives_as: ComponentType,
    /// The part's pins that stand directly on a pin of another part, each
    /// with that part's name.
    pub(super) touching: Vec<(String, String)>,
}

impl SchematicReplacementAuthority {
    pub const fn component_id(&self) -> u64 {
        self.component_id
    }

    /// The same authority for a source that drives as `kind`: a follower's
    /// stimulus's type, which is the one a replacement may not change.
    #[must_use]
    pub const fn driving_as(mut self, kind: ComponentType) -> Self {
        self.drives_as = kind;
        self
    }

    pub fn source_component(&self) -> &Component {
        &self.source_component
    }

    pub fn source_spec(&self) -> &SchematicReplacementSourceSpec {
        &self.source_spec
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchematicReplacementMappingStatus {
    /// Both parts have the name.
    Exact,
    /// The new part answers to the name for one of its own.
    Alias,
    /// Chosen for it ([`SchematicReplacementTargetSpec::with_pin_choices`]).
    Chosen,
    Unmapped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchematicReplacementTerminalMapping {
    pub source: String,
    pub target: Option<String>,
    pub status: SchematicReplacementMappingStatus,
    pub connected: bool,
    /// Direction is advisory in positional SPICE netlists. A false value is
    /// review evidence, not an automatic connectivity rejection.
    pub direction_compatible: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchematicReplacementParameterMapping {
    pub source: String,
    pub target: Option<String>,
    pub status: SchematicReplacementMappingStatus,
    /// What the instance sets it to, when it does.
    pub value: Option<String>,
}

/// Complete compatibility evidence shown before committing replacement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchematicReplacementCompatibility {
    pub component_id: u64,
    pub source_terminal_count: usize,
    pub target_terminal_count: usize,
    pub mapped_terminal_count: usize,
    pub connected_terminal_count: usize,
    pub source_parameter_count: usize,
    pub target_parameter_count: usize,
    pub mapped_parameter_count: usize,
    pub terminal_mappings: Vec<SchematicReplacementTerminalMapping>,
    /// The new part's pins that no pin of the old one goes to.
    pub new_terminals: Vec<String>,
    pub parameter_mappings: Vec<SchematicReplacementParameterMapping>,
}

/// What a replacement makes of the parts it replaces, read before any wire
/// is moved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchematicReplacementReview {
    /// The new part, with a pin chosen for every wired pin of the old ones
    /// that it has no pin of that name for.
    pub target: SchematicReplacementTargetSpec,
    /// The new part's pins those may take.
    pub free_pins: Vec<String>,
    /// What becomes of each part's pins and parameters, in the order the
    /// parts were given.
    pub parts: Vec<SchematicReplacementCompatibility>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchematicReplacementWireEdit {
    pub wire_id: u64,
    pub original_points: Vec<Point>,
    pub replacement_points: Vec<Point>,
    /// Original point index to replacement route index. Connection records
    /// are updated through this map when orthogonal routing inserts a bend.
    pub point_indices: Vec<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchematicReplacementImpact {
    pub component_id: u64,
    pub preserved_connections: usize,
    pub relocated_wire_points: usize,
    pub preserved_parameters: usize,
    pub dropped_parameters: usize,
    /// No-connect marks that went with pins the new master does not have.
    pub dropped_no_connects: usize,
    pub topology_changed: bool,
}

/// Exact candidate produced by compatibility review and applied by commit.
#[derive(Debug, Clone, PartialEq)]
pub struct SchematicReplacementPreview {
    pub component: Component,
    pub connections: Vec<WireConnection>,
    pub wire_edits: Vec<SchematicReplacementWireEdit>,
    /// Each net label that stands on a pin that moves, by its id, and where
    /// it goes with the pin.
    pub label_moves: Vec<(u64, Point)>,
    pub compatibility: SchematicReplacementCompatibility,
    pub impact: SchematicReplacementImpact,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchematicReplacementError {
    ReadOnly,
    SelectExactlyOneInstance,
    StaleAuthority,
    SourceInstanceMissing {
        component_id: u64,
    },
    InvalidSourceContract {
        reason: String,
    },
    InvalidTargetContract {
        reason: String,
    },
    DuplicateTerminalName {
        name: String,
    },
    DuplicateParameterName {
        name: String,
    },
    AmbiguousTerminalAlias {
        name: String,
    },
    AmbiguousParameterAlias {
        name: String,
    },
    UnmappedConnectedTerminal {
        terminal: String,
    },
    MissingRequiredParameter {
        parameter: String,
    },
    MalformedParameterString {
        reason: String,
    },
    // Each wiring refusal names the pin whose wire stops it, and the part in
    // the way by the name the canvas shows: wire ids and points are nothing
    // the author can find.
    StaleConnection {
        terminal: String,
    },
    UnsupportedInteriorConnection {
        terminal: String,
    },
    SharedWireAnchor {
        terminal: String,
    },
    FixedElectricalAnchor {
        terminal: String,
    },
    DegenerateWire {
        terminal: String,
    },
    OrthogonalRouteUnavailable {
        terminal: String,
    },
    /// The pin meets another part's pin with no wire to follow it, and would
    /// leave it.
    PinOnAnotherPin {
        terminal: String,
        reference: String,
        other: String,
    },
    /// It would join wires that were apart, or part ones that were joined.
    ChangesConnections {
        reference: String,
    },
    CoordinateOverflow,
    GeometryCollision {
        other: String,
    },
    NoChanges,
    CommitFailed,
    /// The instance follows a stimulus, whose type is the one it draws.
    FollowsStimulus {
        reference: String,
    },
}

impl fmt::Display for SchematicReplacementError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadOnly => formatter.write_str("The active schematic is read-only."),
            Self::SelectExactlyOneInstance => {
                formatter.write_str("Select exactly one complete component instance to replace.")
            }
            Self::StaleAuthority => formatter.write_str(
                "The selected instance or schematic topology changed; reopen replacement review.",
            ),
            Self::SourceInstanceMissing { component_id } => {
                write!(
                    formatter,
                    "Selected component {component_id} no longer exists."
                )
            }
            Self::InvalidSourceContract { reason } => {
                write!(
                    formatter,
                    "The source instance contract is invalid: {reason}."
                )
            }
            Self::InvalidTargetContract { reason } => {
                write!(formatter, "The replacement target is invalid: {reason}.")
            }
            Self::DuplicateTerminalName { name } => {
                write!(
                    formatter,
                    "Terminal name '{name}' is declared more than once."
                )
            }
            Self::DuplicateParameterName { name } => {
                write!(
                    formatter,
                    "Parameter name '{name}' is declared more than once."
                )
            }
            Self::AmbiguousTerminalAlias { name } => {
                write!(
                    formatter,
                    "Terminal alias '{name}' resolves to more than one target pin."
                )
            }
            Self::AmbiguousParameterAlias { name } => write!(
                formatter,
                "Parameter alias '{name}' resolves to more than one target parameter."
            ),
            Self::UnmappedConnectedTerminal { terminal } => write!(
                formatter,
                "Pin {terminal} is wired, and the new part has no pin left for it."
            ),
            Self::MissingRequiredParameter { parameter } => write!(
                formatter,
                "Required replacement parameter '{parameter}' has no mapped value or default."
            ),
            Self::MalformedParameterString { reason } => {
                write!(formatter, "Component parameters are malformed: {reason}.")
            }
            Self::StaleConnection { terminal } => write!(
                formatter,
                "The wire drawn to pin {terminal} no longer ends on it. Draw the wire back onto \
                 the pin, then try again."
            ),
            Self::UnsupportedInteriorConnection { terminal } => write!(
                formatter,
                "Pin {terminal} sits on the middle of a wire, which cannot follow it. End the \
                 wire at the pin, then try again."
            ),
            Self::SharedWireAnchor { terminal } => write!(
                formatter,
                "The wire end on pin {terminal} is shared with another pin, so it cannot follow \
                 both. Give each pin its own wire, then try again."
            ),
            Self::FixedElectricalAnchor { terminal } => write!(
                formatter,
                "Pin {terminal} cannot move: a junction, net label, bus tap or passing wire \
                 holds the place it stands or the place it would go. Move that, then try again."
            ),
            Self::DegenerateWire { terminal } => write!(
                formatter,
                "The wire on pin {terminal} would shrink to nothing where the pin moves to. Move \
                 the wire, then try again."
            ),
            Self::OrthogonalRouteUnavailable { terminal } => write!(
                formatter,
                "The wire on pin {terminal} cannot be laid square to where the pin moves to. \
                 Move the wire, then try again."
            ),
            Self::PinOnAnotherPin {
                terminal,
                reference,
                other,
            } => write!(
                formatter,
                "Pin {terminal} of {reference} stands directly on a pin of {other}, with no wire \
                 between them. Move the two parts apart and draw a wire from pin to pin, then \
                 try again."
            ),
            Self::ChangesConnections { reference } => write!(
                formatter,
                "The wires of {reference} cannot reach the new part's pins without joining or \
                 parting other wires. Move the wires apart, then try again."
            ),
            Self::CoordinateOverflow => formatter.write_str(
                "The replacement symbol exceeds the supported schematic coordinate range.",
            ),
            Self::GeometryCollision { other } => write!(
                formatter,
                "The new symbol would overlap {other}. Move it away, then try again."
            ),
            Self::NoChanges => formatter
                .write_str("The selected instance already has the reviewed replacement contract."),
            Self::CommitFailed => formatter
                .write_str("The validated instance replacement could not be committed atomically."),
            Self::FollowsStimulus { reference } => write!(
                formatter,
                "{reference} follows a stimulus, so its type is the stimulus's. Make it a local \
                 copy first, or use a stimulus of the type you want."
            ),
        }
    }
}

impl std::error::Error for SchematicReplacementError {}

pub(super) fn default_component_terminals(
    component: &Component,
) -> Vec<SchematicReplacementTerminal> {
    if component.kind == ComponentType::CellInstance {
        return component
            .instance_pin_layout()
            .into_iter()
            .enumerate()
            .map(|(index, (name, offset))| {
                let direction = component
                    .library_cell
                    .as_ref()
                    .and_then(|binding| binding.terminal_dirs.get(index))
                    .copied();
                let mut terminal = SchematicReplacementTerminal::new(
                    name.unwrap_or_else(|| (index + 1).to_string()),
                    offset,
                );
                terminal.direction = direction;
                terminal
            })
            .collect();
    }

    let mut upright = component.clone();
    upright.pos = Point::origin();
    upright.rotation = Rotation::R0;
    upright.mirror_h = false;
    upright.mirror_v = false;
    upright
        .terminal_positions()
        .into_iter()
        .map(|(name, offset)| SchematicReplacementTerminal::new(name, offset))
        .collect()
}

pub fn parse_replacement_parameters_strict(
    input: &str,
) -> Result<std::collections::HashMap<String, String>, SchematicReplacementError> {
    let malformed = |reason| SchematicReplacementError::MalformedParameterString { reason };
    let mut result = std::collections::HashMap::new();
    for entry in crate::parameters::parameter_entries(input) {
        let entry = entry.map_err(malformed)?;
        if !valid_replacement_parameter_name(entry.key) {
            return Err(malformed(format!(
                "'{}' is not a valid parameter name",
                entry.key
            )));
        }
        let value = entry
            .value
            .ok_or_else(|| malformed(format!("parameter '{}' is missing '='", entry.key)))?;
        if value.is_empty() {
            return Err(malformed(format!("parameter '{}' has no value", entry.key)));
        }
        let key = entry.key.to_ascii_lowercase();
        if result.insert(key.clone(), value.to_owned()).is_some() {
            return Err(malformed(format!(
                "parameter '{key}' is assigned more than once"
            )));
        }
    }
    Ok(result)
}

pub fn format_replacement_parameters(
    parameters: &std::collections::HashMap<String, String>,
) -> String {
    let mut parameters = parameters.iter().collect::<Vec<_>>();
    parameters.sort_by_key(|(name, _)| *name);
    parameters
        .into_iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn valid_replacement_parameter_name(name: &str) -> bool {
    crate::parameters::valid_parameter_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_parameter_parser_is_lossless_for_spice_values() {
        let parsed = parse_replacement_parameters_strict(
            r#"m = 2, expr={a + nested({b, c})}, corner="tt slow", path='a\'b'"#,
        )
        .expect("valid SPICE parameter forms");
        assert_eq!(parsed.get("m").map(String::as_str), Some("2"));
        assert_eq!(
            parsed.get("expr").map(String::as_str),
            Some("{a + nested({b, c})}")
        );
        assert_eq!(
            parsed.get("corner").map(String::as_str),
            Some(r#""tt slow""#)
        );
        assert_eq!(parsed.get("path").map(String::as_str), Some(r#"'a\'b'"#));
        let formatted = format_replacement_parameters(&parsed);
        assert_eq!(
            parse_replacement_parameters_strict(&formatted).unwrap(),
            parsed
        );
    }

    #[test]
    fn strict_parameter_parser_rejects_unterminated_or_duplicate_values() {
        assert!(parse_replacement_parameters_strict("expr={a + b").is_err());
        assert!(parse_replacement_parameters_strict("corner=\"tt").is_err());
        assert!(parse_replacement_parameters_strict("m=1 M=2").is_err());
        assert!(parse_replacement_parameters_strict("m = , gain=2").is_err());
        assert!(parse_replacement_parameters_strict("note='").is_err());
        assert!(parse_replacement_parameters_strict(r#"note="a\""#).is_err());
        assert!(parse_replacement_parameters_strict("expr={a + (b]} ").is_err());
        assert!(parse_replacement_parameters_strict("off m=2").is_err());
        assert!(parse_replacement_parameters_strict("note='a'b").is_err());
    }
}
