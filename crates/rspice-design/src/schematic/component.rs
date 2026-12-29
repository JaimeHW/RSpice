//! Component Struct
//!
//! A placed component on the schematic with position, rotation, and properties.

mod card_names;
mod drawn;
mod named_definition;
mod no_connect;
mod pin_net;
mod simulation_exclusion;
mod unchosen_model;
mod written_name;
pub use card_names::{
    CardRole, CouplingCard, CouplingCards, CouplingRefusal, CouplingSource, SourceParasitic,
    SourceParasitics, TransformerCards, WrittenCard, coupling_cards, written_cards,
};
pub use named_definition::{NamedDefinition, names_verilog_family_source};
pub use unchosen_model::{ModelRequirement, UnchosenModel};
pub use written_name::{BehavioralLowering, component_for_engine_device};

use super::component_type::ComponentType;
use super::ground_glyph::GroundGlyph;
use super::label_layout::TextEdge;
use super::label_position::{LabelPosition, ValuePiece};
use super::rotation::Rotation;
use crate::resolved_symbol::{PinNameHang, ResolvedCellSymbol, ResolvedSymbolPin};
use crate::symbol::SymbolDocument;
use rspice_design_model::Point;
use rspice_design_model::symbol_geometry::SymbolTextRotation;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::borrow::Cow;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

// =============================================================================
// Component
// =============================================================================

pub use super::component_display::ComponentDisplayMode;

/// Library/cell/view binding for a generic hierarchical instance.
///
/// This mirrors commercial LCV instance binding where a placed instance points
/// to a library master and selected view.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LibraryCellInstance {
    /// Source library name.
    pub library: String,
    /// Source cell name.
    pub cell: String,
    /// Bound view name (for example: "schematic", "symbol", "veriloga").
    pub view: String,
    /// Optional Verilog-A source file path for netlisting.
    #[serde(default)]
    pub source_path: Option<PathBuf>,
    /// Optional master name override used during netlisting
    /// (for example: Verilog-A module or subcircuit name).
    #[serde(default)]
    pub module_name: Option<String>,
    /// Constrained instance-line template owned by a model-bound symbol.
    /// Supported placeholders are validated before publication and again at
    /// netlist generation; legacy bindings leave this unset and use the
    /// standard X-instance form.
    #[serde(default)]
    pub netlist_template: Option<String>,
    /// The model card a Verilog-A instance binds: the instance line names the
    /// card, and the card names the module and carries its model parameters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_card: Option<String>,
    /// The module as its source declares it, set where an execution binding
    /// gives the deck another name for it. Only the deck's comment reads it.
    #[serde(skip)]
    source_module: Option<String>,
    /// Preferred reference-designator prefix for newly placed instances.
    /// This does not rewrite existing instances when a library definition is
    /// revised.
    #[serde(default)]
    pub reference_prefix: Option<String>,
    /// Ordered, case-insensitive parameter allowlist for model-bound
    /// instances. Empty preserves legacy source-backed cell behavior.
    #[serde(default)]
    pub parameter_order: Vec<String>,
    /// Whether `parameter_order` is a declared contract even when empty: a
    /// compiled module that declares no parameter accepts none. Set where an
    /// execution binding is materialized from its master's current contract;
    /// never persisted, because a placement's copy of a contract goes stale.
    #[serde(skip)]
    parameters_declared: bool,
    /// Terminal order used for schematic connectivity and netlist emission.
    #[serde(default)]
    pub terminal_order: Vec<String>,
    /// Per-terminal directions, parallel to `terminal_order`. When present
    /// and consistent, the instance renders with the direction-aware
    /// generated symbol instead of the generic distributed block.
    #[serde(default)]
    pub terminal_dirs: Vec<super::port::PortDirection>,
    /// Electrical roles parallel to `terminal_order`, read from the source
    /// definition's pin names and pin-order comment. When present and
    /// consistent, the generated symbol places pins by role, and an
    /// amplifier pin set draws the amplifier triangle.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub terminal_roles: Vec<super::port::PinRole>,
    /// The bound subcircuit is a P-channel MOSFET, which its name need not
    /// say: a vendor's power MOSFET, whose card states its channel.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub p_channel: bool,
    /// Distinguishes an explicitly bound zero-port interface from legacy
    /// bindings whose absent terminal metadata still requires compatibility
    /// fallback geometry.
    #[serde(default)]
    pub interface_bound: bool,
    /// Executable functional-part binding: a subcircuit of the embedded
    /// functional library, resolved by the engine with no source file.
    #[serde(default)]
    pub builtin_functional: Option<BuiltinFunctionalInstance>,
    /// Executable build-time generated Verilog-A binding. The frozen identity
    /// is revalidated against the running engine before editing or netlisting.
    #[serde(default)]
    pub generated_veriloga: Option<GeneratedVerilogAInstance>,
    /// A multi-bit converter: the part and the shape its pins are drawn for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builtin_converter: Option<super::converter_catalog::BuiltinConverterInstance>,
    /// An S-parameter block: the shape its pins are drawn for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builtin_nport: Option<super::nport_catalog::BuiltinNPortInstance>,
}

/// Frozen catalog identity for a build-time generated Verilog-A placement.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GeneratedVerilogAInstance {
    pub schema_revision: u32,
    pub stable_id: String,
    pub descriptor_abi_version: u32,
    pub model_name: String,
    pub module_name: String,
    pub source_digest: String,
    pub source_identity: String,
    pub checkpoint_identity: String,
    pub accepted_state_shape_identity: String,
    pub descriptor_signature: String,
}

/// Frozen identity of one functional-part placement.
///
/// The pins and parameter names live on the binding itself; this names the
/// part they were materialized from, so a revised part makes an old
/// placement explicitly stale instead of silently rebinding its pins.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BuiltinFunctionalInstance {
    pub stable_id: String,
    pub subcircuit: String,
    pub symbol_asset: String,
    /// The part's subcircuit as the project keeps it: what every run of the
    /// placement reads, whatever the running build's library writes. None
    /// for a placement made before placements kept their text, which runs
    /// the running build's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<KeptPartText>,
    /// The model card of the named device the placement is, whose name
    /// [`LibraryCellInstance::model_card`] holds, as the project keeps it.
    /// The version is empty for a card the project itself defines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<KeptPartText>,
}

impl BuiltinFunctionalInstance {
    /// Whether `other` places the same part drawn the same way, whatever
    /// text each keeps.
    pub fn same_part(&self, other: &Self) -> bool {
        self.stable_id == other.stable_id
            && self.subcircuit == other.subcircuit
            && self.symbol_asset == other.symbol_asset
    }
}

/// A library part's text as a project keeps it, and the RSpice version whose
/// library wrote it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct KeptPartText {
    /// The part's `.subckt` … `.ends` block, or its model card.
    pub text: String,
    /// The version of RSpice whose library wrote `text`.
    pub version: String,
}

/// The one sentence every authoring surface shows for an iterated designator.
pub const ITERATED_INSTANCE_REJECTION: &str =
    "Iterated instances are not supported — place N instances or use the array tool";

/// The most letters a part's reference prefix has.
const MAX_REFERENCE_PREFIX: usize = 8;

impl LibraryCellInstance {
    /// Create a new library/cell/view binding.
    pub fn new(
        library: impl Into<String>,
        cell: impl Into<String>,
        view: impl Into<String>,
    ) -> Self {
        Self {
            library: library.into(),
            cell: cell.into(),
            view: view.into(),
            source_path: None,
            module_name: None,
            netlist_template: None,
            model_card: None,
            source_module: None,
            reference_prefix: None,
            parameter_order: Vec::new(),
            parameters_declared: false,
            terminal_order: Vec::new(),
            terminal_dirs: Vec::new(),
            terminal_roles: Vec::new(),
            p_channel: false,
            interface_bound: false,
            builtin_functional: None,
            generated_veriloga: None,
            builtin_converter: None,
            builtin_nport: None,
        }
    }

    /// The module as its source declares it: `module_name` unless the deck
    /// calls it something else.
    pub fn source_module(&self) -> Option<&str> {
        self.source_module
            .as_deref()
            .or(self.module_name.as_deref())
    }

    pub fn set_source_module(&mut self, module: impl Into<String>) {
        self.source_module = Some(module.into());
    }

    pub fn is_generated_veriloga(&self) -> bool {
        self.generated_veriloga.is_some()
    }

    pub fn is_builtin_functional(&self) -> bool {
        self.builtin_functional.is_some()
    }

    pub fn is_builtin_converter(&self) -> bool {
        self.builtin_converter.is_some()
    }

    pub fn is_builtin_nport(&self) -> bool {
        self.builtin_nport.is_some()
    }

    pub fn is_executable_builtin(&self) -> bool {
        self.is_builtin_functional()
            || self.is_generated_veriloga()
            || self.is_builtin_converter()
            || self.is_builtin_nport()
    }

    /// The name of the built-in part this places (`AND Gate`,
    /// `Analog-to-Digital Converter`, `S-Parameter Block`, `BSIM-BULK`); None
    /// for a binding of any other cell.
    pub fn part_name(&self) -> Option<&'static str> {
        if let Some(contract) = &self.builtin_functional {
            return super::functional_catalog::functional_part(&contract.stable_id)
                .map(|part| part.display_name);
        }
        if self.is_builtin_nport() {
            return Some(super::nport_catalog::NPORT_DISPLAY_NAME);
        }
        if let Some(contract) = &self.generated_veriloga {
            return super::generated_veriloga_catalog::builtin_veriloga_model(&contract.model_name)
                .map(|model| model.name);
        }
        let contract = self.builtin_converter.as_ref()?;
        super::converter_catalog::converter_part(&contract.stable_id).map(|part| part.display_name)
    }

    /// The name a reader knows this binding's master by: a built-in part's
    /// own, since its cell is the subcircuit or model the deck calls, else the
    /// cell's.
    pub fn master_name(&self) -> &str {
        self.part_name().unwrap_or(&self.cell)
    }

    /// [`Self::part_name`] of the built-in part whose master is
    /// `library`/`cell`, for a reader of a resolved design, which holds the
    /// master's reference alone.
    pub fn part_name_of(library: &str, cell: &str) -> Option<&'static str> {
        use super::{converter_catalog, functional_catalog, generated_veriloga_catalog};
        if library != "rspice" {
            return None;
        }
        let functional = (functional_catalog::functional_parts().iter())
            .find(|part| part.subcircuit == cell)
            .map(|part| part.display_name);
        let converter = (converter_catalog::converter_parts().iter())
            .find(|part| part.model_type == cell)
            .map(|part| part.display_name);
        functional
            .or_else(|| {
                generated_veriloga_catalog::builtin_veriloga_model(cell).map(|model| model.name)
            })
            .or(converter)
            .or_else(|| {
                (cell == super::nport_catalog::NPORT_CELL)
                    .then_some(super::nport_catalog::NPORT_DISPLAY_NAME)
            })
    }

    /// The authored artwork a compiled built-in placement draws with.
    pub fn builtin_symbol_asset(&self) -> Option<&str> {
        self.builtin_functional
            .as_ref()
            .map(|contract| contract.symbol_asset.as_str())
    }

    /// Bind this instance to the parameters its master declares, in emission
    /// order, or to none when the master states no contract and its instances'
    /// parameters pass through unchecked.
    pub fn declare_parameters(&mut self, order: Option<Vec<String>>) {
        self.parameters_declared = order.is_some();
        self.parameter_order = order.unwrap_or_default();
    }

    /// Whether an override `parameter_order` does not name is refused rather
    /// than passed through.
    pub fn parameters_declared(&self) -> bool {
        self.parameters_declared || !self.parameter_order.is_empty()
    }

    /// Bind this instance to a cell interface: terminal order and
    /// directions in one move, so the pair can never go out of step.
    pub fn bind_interface(&mut self, ports: &[super::port::PortSpec]) {
        self.terminal_order = ports.iter().map(|port| port.name.clone()).collect();
        self.terminal_dirs = ports.iter().map(|port| port.direction).collect();
        self.terminal_roles.clear();
        self.interface_bound = true;
    }

    /// Bind an interface whose pin roles are known, parallel to `ports`.
    /// Each port's direction is its role's.
    pub fn bind_interface_with_roles(
        &mut self,
        ports: &[super::port::PortSpec],
        roles: &[super::port::PinRole],
    ) {
        self.bind_interface(ports);
        if roles.len() == ports.len() {
            self.terminal_dirs = roles.iter().map(|role| role.direction()).collect();
            self.terminal_roles = roles.to_vec();
        }
    }

    /// The block the catalog sets for this binding, for `ports`, its bound
    /// interface: a converter's or functional part's own pin geometry; a
    /// shipped compact model's device glyph; for other catalog artwork, the
    /// block the artwork's terminals were drawn against. None for a binding
    /// the catalog does not draw.
    pub fn catalog_block(
        &self,
        ports: &[super::port::PortSpec],
    ) -> Option<crate::symbol_generation::GeneratedSymbol> {
        super::converter_catalog::converter_block_symbol(self)
            .or_else(|| super::nport_catalog::nport_block_symbol(self))
            .or_else(|| super::functional_catalog::functional_block_symbol(self))
            .or_else(|| {
                super::generated_veriloga_catalog::compact_model_glyph(self)
                    .map(|glyph| glyph.block(ports))
            })
            .or_else(|| {
                self.builtin_symbol_asset()?;
                Some(crate::symbol_generation::generate_artwork_block(ports))
            })
    }

    /// The block an instance of this binding draws for `ports`: the one the
    /// catalog sets, otherwise the symbol the generation rules give the
    /// interface and its roles, a transistor drawn by the channel its card
    /// states or else its cell's name.
    pub fn generated_block(
        &self,
        ports: &[super::port::PortSpec],
    ) -> crate::symbol_generation::GeneratedSymbol {
        use crate::symbol_generation::{Channel, generate_cell_symbol, generate_transistor};
        self.catalog_block(ports).unwrap_or_else(|| {
            let roles = self.interface_roles();
            self.p_channel
                .then(|| generate_transistor(ports, roles, Channel::P))
                .flatten()
                .unwrap_or_else(|| generate_cell_symbol(ports, roles, &self.cell))
        })
    }

    /// The bound pin roles, when they describe the bound interface.
    pub fn interface_roles(&self) -> &[super::port::PinRole] {
        if self.terminal_roles.len() == self.terminal_order.len() {
            &self.terminal_roles
        } else {
            &[]
        }
    }

    /// Conductors behind each bound terminal, parallel to `terminal_order`.
    ///
    /// A terminal named `DATA[7:0]` is one drawn pin carrying eight nodes.
    /// The widths are read from the frozen terminal names rather than stored
    /// beside them, so a placement can never remember a width its own
    /// interface contradicts.
    pub fn terminal_widths(&self) -> Vec<usize> {
        self.terminal_order
            .iter()
            .map(|terminal| rspice_design_model::bus::declared_width(terminal))
            .collect()
    }

    /// Total nodes an instance card emits for this binding.
    pub fn terminal_node_count(&self) -> usize {
        self.terminal_widths().iter().sum()
    }

    pub fn effective_reference_prefix(&self) -> Option<&str> {
        self.reference_prefix
            .as_deref()
            .map(str::trim)
            .filter(|prefix| {
                !prefix.is_empty()
                    && prefix.len() <= MAX_REFERENCE_PREFIX
                    && prefix
                        .chars()
                        .all(|character| character.is_ascii_alphabetic())
            })
    }

    /// The bound interface as port specs, when directions are available
    /// and consistent with the terminal order.
    pub fn interface(&self) -> Option<Vec<super::port::PortSpec>> {
        if (!self.interface_bound && self.terminal_order.is_empty())
            || self.terminal_dirs.len() != self.terminal_order.len()
        {
            return None;
        }
        Some(
            self.terminal_order
                .iter()
                .zip(&self.terminal_dirs)
                .map(|(name, &direction)| super::port::PortSpec {
                    name: name.clone(),
                    direction,
                })
                .collect(),
        )
    }
}

/// How many identical copies of its master one placed instance stands for.
///
/// The flattener reads `M=` on an X line as a physical multiplier and accepts
/// any finite, strictly positive value, so half a unit device is a legitimate
/// request and is deliberately not rounded to a whole count here.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct InstanceMultiplicity(f64);

impl InstanceMultiplicity {
    /// Reserved parameter spelling this value owns.
    pub const PARAMETER_NAME: &'static str = "m";

    /// Shown wherever `m` is refused as an ordinary parameter name, so the
    /// authoring gate and the netlist gate say the same thing.
    pub const RESERVED_GUIDANCE: &'static str = "To place this cell, rename the model parameter or alias M, update its references and recompile. The schematic reserves m for parallel copies ($mfactor).";

    pub fn new(value: f64) -> Result<Self, String> {
        if !value.is_finite() || value <= 0.0 {
            return Err(format!(
                "multiplicity must be a finite number greater than zero, not `{value}`"
            ));
        }
        Ok(Self(value))
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let value = text.parse::<f64>().map_err(|_| {
            format!("multiplicity must be a finite number greater than zero, not `{text}`")
        })?;
        Self::new(value)
    }

    pub const fn value(self) -> f64 {
        self.0
    }
}

impl fmt::Display for InstanceMultiplicity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

impl<'de> Deserialize<'de> for InstanceMultiplicity {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        // Earlier RON writers emitted the tuple-newtype wrapper, while the
        // reader expected a scalar. Accept those saved values as well as the
        // canonical scalar used by JSON and new RON documents.
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct LegacyNamed {
            #[serde(rename = "InstanceMultiplicity")]
            value: f64,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Persisted {
            Scalar(f64),
            Legacy((f64,)),
            Named(LegacyNamed),
        }
        let value = match Persisted::deserialize(deserializer)? {
            Persisted::Scalar(value) | Persisted::Legacy((value,)) => value,
            Persisted::Named(LegacyNamed { value }) => value,
        };
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

/// The drawn block of a bound cell instance: every pin with the body edge it
/// belongs to, and the body outline those leads land on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceBlock {
    pub pins: Vec<crate::symbol_generation::GeneratedPin>,
    pub body: (Point, Point),
    /// The body as polylines, each with whether it closes.
    pub outline: Vec<(Vec<Point>, bool)>,
}

/// A placed component on the schematic
///
/// Components are circuit elements placed on the schematic canvas.
/// Each component has a position, rotation, reference designator (name),
/// value, and optional parameters.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(from = "PersistedComponent")]
pub struct Component {
    /// Unique identifier within the schematic
    pub id: u64,

    /// Component type (resistor, capacitor, etc.)
    pub kind: ComponentType,

    /// Position on grid (in grid units, not pixels)
    pub pos: Point,

    /// Rotation (0, 90, 180, or 270 degrees)
    pub rotation: Rotation,

    /// Component reference designator (e.g., "R1", "C2", "U3")
    pub name: String,

    /// Component value (e.g., "1k", "10u", "LM741")
    pub value: String,

    /// Additional SPICE parameters (e.g., "TC=0.01,0.001")
    pub params: String,

    /// Optional schematic symbol variant identifier.
    ///
    /// This is a UI-only appearance choice and is never emitted into the
    /// generated SPICE netlist.
    #[serde(default)]
    pub symbol_variant: Option<String>,

    /// The glyph a ground draws: RSpice's own, or the flag of the tool it was
    /// imported from. Display only; a chosen skin replaces it.
    #[serde(default, skip_serializing_if = "GroundGlyph::is_native")]
    pub ground_glyph: GroundGlyph,

    /// The artwork of the drawing this part was imported from, when that
    /// drawing's own symbol could be read. A part keeps its native electrical
    /// identity and draws this in place of RSpice's symbol; the drawing's
    /// pins, under the native terminal names, are its terminals.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_source_symbol"
    )]
    source_symbol: Option<Arc<ResolvedCellSymbol>>,

    /// That `source_symbol` is RSpice's own glyph at the drawing's pins, and
    /// not artwork the drawing brought.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    source_symbol_is_glyph: bool,

    /// Name label position (Auto for smart placement, Custom for user-defined)
    #[serde(default)]
    pub name_label_pos: LabelPosition,

    /// Value label position (Auto for smart placement, Custom for user-defined)
    #[serde(default)]
    pub value_label_pos: LabelPosition,

    /// The value as a drawing imported from another tool letters it, in
    /// pieces each at its own place and size. Display only, and only while
    /// the pieces still spell `value`: an edited value letters as one text
    /// at `value_label_pos` again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub value_pieces: Vec<ValuePiece>,

    /// Durable per-instance label visibility override.
    #[serde(default)]
    pub display_mode: ComponentDisplayMode,

    /// Horizontal mirror (flip left/right)
    ///
    /// When true, the component is mirrored horizontally (about Y-axis).
    /// This is essential for proper transistor orientation (e.g., NMOS with
    /// drain on left vs right). Matches Cadence Virtuoso 'H' key behavior.
    #[serde(default)]
    pub mirror_h: bool,

    /// Vertical mirror (flip up/down)
    ///
    /// When true, the component is mirrored vertically (about X-axis).
    /// Matches Cadence Virtuoso 'V' key behavior.
    #[serde(default)]
    pub mirror_v: bool,

    /// Optional bound library/cell/view metadata for hierarchical instances.
    ///
    /// When present, this component is a generic cell instance (X element style)
    /// and uses dynamic terminal layout derived from `terminal_order`.
    #[serde(default)]
    pub library_cell: Option<LibraryCellInstance>,

    /// Typed instance multiplicity emitted as `m=` on a cell instance line.
    ///
    /// `None` is the engine's implicit one. Holding the value here instead of
    /// in `params` is what keeps it out of free-text parameter input, where a
    /// misspelling would reach the flattener as an ordinary formal parameter
    /// and quietly stop multiplying anything.
    #[serde(default)]
    pub multiplicity: Option<InstanceMultiplicity>,

    /// The stimulus this source follows, if any.
    ///
    /// A follower's `value` and `params` hold only what the source owns; what
    /// it drives is read from the stimulus through
    /// `StimulusLibrary::driven`, never from this component's own fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follows: Option<crate::stimulus_library::definition::StimulusId>,

    /// The pins the author marked as meant to stay open, by terminal name.
    ///
    /// Drawing and design check only: the deck writes each such pin as the
    /// node of its own it always was. See [`Component::is_no_connect`].
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    no_connect_pins: std::collections::BTreeSet<String>,

    /// The net each of these pins joins by itself, by terminal name.
    /// See [`Component::pin_net`].
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pin_nets: std::collections::BTreeMap<String, String>,

    /// The author left this part out of simulation: it stays on the sheet,
    /// drawn dimmed, and neither it nor its connections reach a netlist.
    /// See [`Component::is_excluded_from_simulation`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    excluded_from_simulation: bool,
}

/// Component fields exactly as a project file on disk spells them.
///
/// Decoding through this shape gives [`Component`] one migration point: a `m=`
/// written into `params` before the multiplicity became a typed field moves
/// onto the instance as the document loads, so a design keeps the multiplier
/// it was simulated with.
#[derive(Deserialize)]
struct PersistedComponent {
    id: u64,
    kind: ComponentType,
    pos: Point,
    rotation: Rotation,
    name: String,
    value: String,
    params: String,
    #[serde(default)]
    symbol_variant: Option<String>,
    #[serde(default)]
    ground_glyph: GroundGlyph,
    #[serde(default)]
    source_symbol: Option<SymbolDocument>,
    #[serde(default)]
    source_symbol_is_glyph: bool,
    #[serde(default)]
    name_label_pos: LabelPosition,
    #[serde(default)]
    value_label_pos: LabelPosition,
    #[serde(default)]
    value_pieces: Vec<ValuePiece>,
    #[serde(default)]
    display_mode: ComponentDisplayMode,
    #[serde(default)]
    mirror_h: bool,
    #[serde(default)]
    mirror_v: bool,
    #[serde(default)]
    library_cell: Option<LibraryCellInstance>,
    #[serde(default)]
    multiplicity: Option<InstanceMultiplicity>,
    #[serde(default)]
    follows: Option<crate::stimulus_library::definition::StimulusId>,
    #[serde(default)]
    no_connect_pins: std::collections::BTreeSet<String>,
    #[serde(default)]
    pin_nets: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    excluded_from_simulation: bool,
}

fn source_symbol(document: SymbolDocument) -> Arc<ResolvedCellSymbol> {
    Arc::new(ResolvedCellSymbol::from_authored_document(document, &[]))
}

fn serialize_source_symbol<S: Serializer>(
    symbol: &Option<Arc<ResolvedCellSymbol>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    symbol
        .as_ref()
        .map(|symbol| symbol.document())
        .serialize(serializer)
}

impl From<PersistedComponent> for Component {
    fn from(persisted: PersistedComponent) -> Self {
        let mut component = Self {
            id: persisted.id,
            kind: persisted.kind,
            pos: persisted.pos,
            rotation: persisted.rotation,
            name: persisted.name,
            value: persisted.value,
            params: persisted.params,
            symbol_variant: persisted.symbol_variant,
            ground_glyph: persisted.ground_glyph,
            source_symbol: persisted.source_symbol.map(source_symbol),
            source_symbol_is_glyph: persisted.source_symbol_is_glyph,
            name_label_pos: persisted.name_label_pos,
            value_label_pos: persisted.value_label_pos,
            value_pieces: persisted.value_pieces,
            display_mode: persisted.display_mode,
            mirror_h: persisted.mirror_h,
            mirror_v: persisted.mirror_v,
            library_cell: persisted.library_cell,
            multiplicity: persisted.multiplicity,
            follows: persisted.follows,
            no_connect_pins: persisted.no_connect_pins,
            pin_nets: persisted.pin_nets,
            excluded_from_simulation: persisted.excluded_from_simulation,
        };
        component.adopt_params_multiplicity();
        component.adopt_engine_source_parameter_spellings();
        component
    }
}

impl Component {
    /// Whether this draws what `other` draws, wherever the two stand.
    pub(super) fn is_drawn_as(&self, other: &Self) -> bool {
        let Self {
            id: _,
            pos: _,
            kind,
            rotation,
            name,
            value,
            params,
            symbol_variant,
            ground_glyph,
            source_symbol,
            source_symbol_is_glyph,
            name_label_pos,
            value_label_pos,
            value_pieces,
            display_mode,
            mirror_h,
            mirror_v,
            library_cell,
            multiplicity,
            follows,
            no_connect_pins,
            pin_nets,
            excluded_from_simulation: _,
        } = self;
        *rotation == other.rotation
            && *mirror_h == other.mirror_h
            && *mirror_v == other.mirror_v
            && *kind == other.kind
            && *name == other.name
            && *value == other.value
            && *params == other.params
            && *symbol_variant == other.symbol_variant
            && *ground_glyph == other.ground_glyph
            && *source_symbol == other.source_symbol
            && *source_symbol_is_glyph == other.source_symbol_is_glyph
            && *name_label_pos == other.name_label_pos
            && *value_label_pos == other.value_label_pos
            && *value_pieces == other.value_pieces
            && *display_mode == other.display_mode
            && *library_cell == other.library_cell
            && *multiplicity == other.multiplicity
            && *follows == other.follows
            && *no_connect_pins == other.no_connect_pins
            && *pin_nets == other.pin_nets
    }

    /// Create a new component with default values
    ///
    /// A new source is made with the parameters its type is created with
    /// ([`crate::stimulus_library::defaults::created_params`]): a multi-tone
    /// sine's added tone.
    ///
    /// # Arguments
    /// * `id` - Unique identifier
    /// * `kind` - Component type
    /// * `pos` - Position on the grid
    pub fn new(id: u64, kind: ComponentType, pos: Point) -> Self {
        Self {
            id,
            kind,
            pos,
            rotation: Rotation::default(),
            name: String::new(),
            value: String::new(),
            params: crate::stimulus_library::defaults::created_params_text(kind),
            symbol_variant: None,
            ground_glyph: GroundGlyph::Native,
            source_symbol: None,
            source_symbol_is_glyph: false,
            name_label_pos: LabelPosition::Auto,
            value_label_pos: LabelPosition::Auto,
            value_pieces: Vec::new(),
            display_mode: ComponentDisplayMode::Inherit,
            mirror_h: false,
            mirror_v: false,
            library_cell: None,
            multiplicity: None,
            follows: None,
            no_connect_pins: std::collections::BTreeSet::new(),
            pin_nets: std::collections::BTreeMap::new(),
            excluded_from_simulation: false,
        }
    }

    /// Move a free-text `m=` on a cell instance onto the typed multiplicity.
    ///
    /// On an X line `m` is the flattener's physical multiplier rather than a
    /// subcircuit parameter, so it is instance state and never parameter text.
    /// A spelling the typed field cannot hold stays in `params`, where netlist
    /// generation names it instead of discarding it. Primitive devices keep
    /// their own `m` parameter untouched — there it really is a device
    /// parameter on the card.
    pub fn adopt_params_multiplicity(&mut self) {
        if self.kind != ComponentType::CellInstance || self.multiplicity.is_some() {
            return;
        }
        if crate::parameters::validate_parameter_text(&self.params).is_err() {
            return;
        }
        let params = crate::parameters::parse_params_string(&self.params);
        let Some(authored) = params.get(InstanceMultiplicity::PARAMETER_NAME) else {
            return;
        };
        let Ok(multiplicity) = InstanceMultiplicity::parse(authored) else {
            return;
        };
        if let Ok(updated) = crate::parameters::set_parameter_value(
            &self.params,
            InstanceMultiplicity::PARAMETER_NAME,
            "",
        ) {
            self.multiplicity = Some(multiplicity);
            self.params = updated;
        }
    }

    /// Rename a source parameter this app once spelled differently from the
    /// engine, so that every reader downstream sees one spelling.
    ///
    /// There is exactly one such field. `SFFM`'s fifth positional argument is
    /// the modulating frequency, which `SourceSpec::Sffm` and ngspice both call
    /// `FM` and which the property sheet used to call `FS` — the same
    /// disagreement `AM` never had, because its sheet was written against the
    /// engine's names. Reading the old spelling here rather than at each of the
    /// five places that consume source parameters is what makes the rename
    /// total: after this point `fs` does not exist, so no consumer can be the
    /// one that forgot to accept it. A card authored either way emits the same
    /// bytes, because the positional list is positional.
    fn adopt_engine_source_parameter_spellings(&mut self) {
        if !matches!(
            self.kind,
            ComponentType::VoltageSourceSffm | ComponentType::CurrentSourceSffm
        ) {
            return;
        }
        if crate::parameters::validate_parameter_text(&self.params).is_err() {
            return;
        }
        let params = crate::parameters::parse_params_string(&self.params);
        if !params.contains_key("fs") {
            return;
        }
        // An explicit `fm=` wins: it is the current spelling, and a document
        // carrying both was written by something that already knew the new one.
        let mut parts = Vec::new();
        for entry in crate::parameters::parameter_entries(&self.params) {
            let Ok(entry) = entry else {
                return;
            };
            if entry.key.eq_ignore_ascii_case("fs") {
                if !params.contains_key("fm") {
                    parts.push(format!("fm{}", &entry.raw[entry.key.len()..]));
                }
            } else {
                parts.push(entry.raw.to_owned());
            }
        }
        self.params = parts.join(" ");
    }

    /// Create a component with name and value
    pub fn with_name_value(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.name = name.into();
        self.value = value.into();
        self
    }

    /// Create a component with a specific schematic symbol variant.
    pub fn with_symbol_variant(mut self, symbol_variant: impl Into<String>) -> Self {
        self.symbol_variant = Some(symbol_variant.into());
        self
    }

    /// Create a component with rotation
    pub fn with_rotation(mut self, rotation: Rotation) -> Self {
        self.rotation = rotation;
        self
    }

    /// Create a component with horizontal mirror
    ///
    /// Horizontal mirror flips the component about the Y-axis (left/right swap).
    pub fn with_mirror_h(mut self, mirror_h: bool) -> Self {
        self.mirror_h = mirror_h;
        self
    }

    /// Create a component with vertical mirror
    ///
    /// Vertical mirror flips the component about the X-axis (up/down swap).
    pub fn with_mirror_v(mut self, mirror_v: bool) -> Self {
        self.mirror_v = mirror_v;
        self
    }

    /// Attach a library/cell/view binding to this instance.
    pub fn with_library_cell(mut self, library_cell: LibraryCellInstance) -> Self {
        self.library_cell = Some(library_cell);
        super::nport_catalog::take_armed_file(&mut self);
        self
    }

    /// Toggle horizontal mirror
    pub fn toggle_mirror_h(&mut self) {
        self.mirror_h = !self.mirror_h;
    }

    /// Toggle vertical mirror
    pub fn toggle_mirror_v(&mut self) {
        self.mirror_v = !self.mirror_v;
    }

    /// Get terminal positions in world coordinates
    ///
    /// Returns terminal positions accounting for component position, rotation, and mirror.
    /// Each terminal is identified by name (e.g., "+", "-", "B", "C", "E").
    ///
    /// This is used for:
    /// - Wire snapping to terminals
    /// - Netlist generation
    /// - Rubber-banding during component moves
    pub fn terminal_positions(&self) -> Vec<(&'static str, Point)> {
        if self.library_cell.is_some()
            && let Some(symbol) = &self.source_symbol
        {
            return symbol
                .connectable_pins()
                .enumerate()
                .map(|(idx, pin)| {
                    let transformed = self.transform_point(symbol.effective_pin_offset(pin));
                    (
                        Self::terminal_label(idx),
                        Point::new(
                            self.pos.x.saturating_add(transformed.x),
                            self.pos.y.saturating_add(transformed.y),
                        ),
                    )
                })
                .collect();
        }
        if self.library_cell.is_some() {
            return self
                .instance_pin_layout()
                .into_iter()
                .enumerate()
                .map(|(idx, (_, offset))| {
                    let transformed = self.transform_point(offset);
                    (
                        Self::terminal_label(idx),
                        Point::new(
                            self.pos.x.saturating_add(transformed.x),
                            self.pos.y.saturating_add(transformed.y),
                        ),
                    )
                })
                .collect();
        }

        // Terminal offsets are component-type specific and defined in ComponentType
        self.kind
            .terminal_offsets()
            .iter()
            .map(|&(name, offset)| {
                let transformed =
                    self.transform_point(self.source_pin_offset(name).unwrap_or(offset));
                (
                    name,
                    Point::new(
                        self.pos.x.saturating_add(transformed.x),
                        self.pos.y.saturating_add(transformed.y),
                    ),
                )
            })
            .collect()
    }

    /// Where a part of `kind`, turned so, stands when the pointer holding it
    /// is at `place`. A part with one pin is held by that pin, so a click on a
    /// wire or a pin connects it there; any other is held by its origin.
    pub fn held_at(kind: ComponentType, place: Point, rotation: Rotation, mirror_h: bool) -> Point {
        let part = Self::new(0, kind, Point::origin())
            .with_rotation(rotation)
            .with_mirror_h(mirror_h);
        match part.terminal_positions().as_slice() {
            [(_, pin)] => Point::new(place.x.saturating_sub(pin.x), place.y.saturating_sub(pin.y)),
            _ => place,
        }
    }

    /// Get terminal positions in world coordinates, using a resolved authored
    /// cell symbol when one is available for a placed cell instance.
    pub fn terminal_positions_resolved(
        &self,
        resolved_symbol: Option<&crate::resolved_symbol::ResolvedCellSymbol>,
    ) -> Vec<(String, Point)> {
        if self.kind == ComponentType::CellInstance
            && let Some(resolved_symbol) = self.source_symbol().or(resolved_symbol)
        {
            return resolved_symbol
                .connectable_pins()
                .map(|pin| {
                    let transformed =
                        self.transform_point(resolved_symbol.effective_pin_offset(pin));
                    (
                        pin.name.clone(),
                        Point::new(
                            self.pos.x.saturating_add(transformed.x),
                            self.pos.y.saturating_add(transformed.y),
                        ),
                    )
                })
                .collect();
        }

        self.terminal_positions()
            .into_iter()
            .map(|(name, pos)| (name.to_owned(), pos))
            .collect()
    }

    /// [`Self::terminal_positions_resolved`] with each pin by the name its
    /// cell gives it. Where no symbol names the pins of a cell's block, that
    /// counts them instead, and a cell given another pin counts the ones
    /// after it anew.
    pub fn named_terminal_positions(
        &self,
        resolved_symbol: Option<&crate::resolved_symbol::ResolvedCellSymbol>,
    ) -> Vec<(String, Point)> {
        let mut pins = self.terminal_positions_resolved(resolved_symbol);
        if self.source_symbol().or(resolved_symbol).is_none() {
            for ((name, _), (named, _)) in pins.iter_mut().zip(self.instance_pin_layout()) {
                if let Some(named) = named {
                    *name = named;
                }
            }
        }
        pins
    }

    /// Local pin layout of a bound cell instance, in interface order:
    /// `(port name when known, unrotated offset)`. Direction-aware when the
    /// binding carries directions; the legacy distributed block otherwise.
    /// Drawing and terminal extraction both read this, so the symbol and
    /// the connectivity can never disagree.
    pub fn instance_pin_layout(&self) -> Vec<(Option<String>, Point)> {
        self.instance_block_pins()
            .into_iter()
            .map(|pin| ((!pin.name.is_empty()).then_some(pin.name), pin.offset))
            .collect()
    }

    /// Local pin layout with the body edge each pin is drawn against.
    ///
    /// Everything that draws a block — canvas, printed sheet —
    /// needs the edge, not just the point: it is what decides which way a
    /// lead runs and which way its name reads. An unnamed legacy terminal
    /// comes back with an empty name.
    pub fn instance_block_pins(&self) -> Vec<crate::symbol_generation::GeneratedPin> {
        self.instance_block().pins
    }

    /// The whole drawn block: its pins, their edges, and the body they meet.
    pub fn instance_block(&self) -> InstanceBlock {
        use crate::symbol_generation::GeneratedPin;

        let Some(cell) = &self.library_cell else {
            return InstanceBlock {
                pins: Vec::new(),
                body: (Point::origin(), Point::origin()),
                outline: Vec::new(),
            };
        };

        if let Some(ports) = cell.interface() {
            let generated = cell.generated_block(&ports);
            return InstanceBlock {
                body: generated.body_bounds(),
                outline: generated.body_outline(),
                pins: generated.pins,
            };
        }

        // A cell bound by terminal order alone has no direction contract, so
        // its pins are distributed left and right over the full body height.
        // The body is drawn one pin pitch past them, keeping every lead on
        // the outline rather than at a corner.
        let pin_count = if cell.terminal_order.is_empty() {
            self.kind.terminal_count()
        } else {
            cell.terminal_order.len()
        };
        let (width, height) = self.symbol_dimensions();
        let half_width = crate::symbol_generation::body_half_width(width);
        let half_height = crate::symbol_generation::body_half_height(height)
            + crate::symbol_generation::GENERATED_STUB;
        let pins = self
            .dynamic_terminal_offsets(pin_count)
            .into_iter()
            .enumerate()
            .map(|(idx, offset)| {
                let left = offset.x < 0;
                GeneratedPin {
                    name: cell.terminal_order.get(idx).cloned().unwrap_or_default(),
                    direction: if left {
                        rspice_design_model::port::PortDirection::In
                    } else {
                        rspice_design_model::port::PortDirection::Out
                    },
                    side: if left {
                        rspice_design_model::symbol_pin::SymbolPinSide::Left
                    } else {
                        rspice_design_model::symbol_pin::SymbolPinSide::Right
                    },
                    offset,
                }
            })
            .collect();
        let (min, max) = (
            Point::new(-half_width, -half_height),
            Point::new(half_width, half_height),
        );
        InstanceBlock {
            pins,
            outline: vec![(
                vec![min, Point::new(max.x, min.y), max, Point::new(min.x, max.y)],
                true,
            )],
            body: (min, max),
        }
    }

    fn dynamic_terminal_offsets(&self, pin_count: usize) -> Vec<Point> {
        if pin_count == 0 {
            return Vec::new();
        }

        let (w, h) = self.symbol_dimensions();
        let hw = w / 2;
        let hh = h / 2;

        if pin_count == 1 {
            return vec![Point::new(-hw, 0)];
        }
        if pin_count == 2 {
            return vec![Point::new(-hw, 0), Point::new(hw, 0)];
        }

        let left_count = pin_count.div_ceil(2);
        let right_count = pin_count - left_count;
        let left_y = Self::distributed_pin_axis(left_count, hh);
        let right_y = Self::distributed_pin_axis(right_count, hh);

        let mut points = Vec::with_capacity(pin_count);
        for y in left_y {
            points.push(Point::new(-hw, y));
        }
        for y in right_y {
            points.push(Point::new(hw, y));
        }
        points
    }

    fn distributed_pin_axis(count: usize, half_height: i32) -> Vec<i32> {
        if count == 0 {
            return Vec::new();
        }
        if count == 1 {
            return vec![0];
        }

        let span = half_height * 2;
        (0..count)
            .map(|idx| -half_height + ((idx as i32 * span) / ((count - 1) as i32)))
            .collect()
    }

    fn terminal_label(idx: usize) -> &'static str {
        const LABELS: [&str; 24] = [
            "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15", "16",
            "17", "18", "19", "20", "21", "22", "23", "24",
        ];
        LABELS.get(idx).copied().unwrap_or("P")
    }

    /// Box that authored artwork for this instance is drawn in, and the
    /// terminal offsets it is matched against.
    ///
    /// Artwork is authored against the nominal block. A body widened to
    /// print long pin names must therefore stretch the leads that reach it,
    /// never the drawing — otherwise every extra character of a port name
    /// would distort the glyph a little further. A functional part that
    /// places its own pins is authored against its own block, whatever its
    /// width, so it is drawn in that block.
    pub fn artwork_dimensions(&self) -> (i32, i32) {
        if let Some(glyph) = self.device_glyph() {
            return glyph.artwork_size();
        }
        if let Some(block) = self
            .library_cell
            .as_ref()
            .and_then(super::functional_catalog::functional_block_symbol)
        {
            return block.dimensions();
        }
        let (width, height) = self.symbol_dimensions();
        (width.min(crate::symbol_generation::GENERATED_WIDTH), height)
    }

    /// The device glyph this instance draws, when it places a shipped
    /// compact model.
    pub fn device_glyph(&self) -> Option<super::generated_veriloga_catalog::DeviceGlyph> {
        super::generated_veriloga_catalog::compact_model_glyph(self.library_cell.as_ref()?)
    }

    /// The authored artwork this instance of a compiled built-in draws: its
    /// catalog artwork, or a compact model's device glyph in the polarity
    /// its parameters give it.
    pub fn builtin_artwork(&self) -> Option<&str> {
        let binding = self.library_cell.as_ref()?;
        binding.builtin_symbol_asset().or_else(|| {
            self.device_glyph()
                .map(|glyph| glyph.asset(binding, &self.params))
        })
    }

    /// How a name the artwork letters, reaching `reach` from its anchor, is
    /// set once the instance is placed: the edge of its run at the anchor
    /// along its reading and across it, and whether it reads upward. A name
    /// reaching along one axis only is set level in the symbol's own frame
    /// and turns a quarter with the instance; any other stays level,
    /// reaching the way it was set.
    pub fn artwork_name_setting(&self, reach: Point) -> (TextEdge, TextEdge, bool) {
        let turned = self.transform_point(reach);
        let edge = |step: i32| match step.signum() {
            1 => TextEdge::Start,
            -1 => TextEdge::End,
            _ => TextEdge::Center,
        };
        let quarter = matches!(self.rotation, Rotation::R90 | Rotation::R270);
        if quarter && (reach.x == 0) != (reach.y == 0) {
            // Read upward, a run starts at its foot.
            (edge(-turned.y), edge(turned.x), true)
        } else {
            (edge(turned.x), edge(turned.y), false)
        }
    }

    /// The terminal names the artwork letters beside its terminals: a
    /// device glyph's back gates, thermal nodes and extras.
    pub fn artwork_terminal_names(&self) -> Vec<super::generated_veriloga_catalog::GlyphName> {
        let Some(ports) = self
            .library_cell
            .as_ref()
            .and_then(LibraryCellInstance::interface)
        else {
            return Vec::new();
        };
        self.device_glyph()
            .map(|glyph| glyph.names(&ports))
            .unwrap_or_default()
    }

    /// Terminal offsets as authored artwork draws them, in interface order;
    /// for a device glyph, the terminals its core artwork reaches.
    pub fn artwork_pin_offsets(&self) -> Vec<Point> {
        if let Some(glyph) = self.device_glyph() {
            return glyph.core_offsets();
        }
        let (artwork_width, _) = self.artwork_dimensions();
        self.instance_block_pins()
            .into_iter()
            .map(|pin| match pin.side {
                rspice_design_model::symbol_pin::SymbolPinSide::Left => {
                    Point::new(-artwork_width / 2, pin.offset.y)
                }
                rspice_design_model::symbol_pin::SymbolPinSide::Right => {
                    Point::new(artwork_width / 2, pin.offset.y)
                }
                rspice_design_model::symbol_pin::SymbolPinSide::Top
                | rspice_design_model::symbol_pin::SymbolPinSide::Bottom => pin.offset,
            })
            .collect()
    }

    /// Leads that carry authored artwork out to terminals it does not reach,
    /// as `(artwork edge, terminal)` pairs in unrotated symbol coordinates;
    /// for a device glyph, the extras drawn beside its core artwork.
    pub fn artwork_lead_extensions(&self) -> Vec<(Point, Point)> {
        if let Some(glyph) = self.device_glyph() {
            return glyph.extra_segments();
        }
        self.artwork_pin_offsets()
            .into_iter()
            .zip(self.instance_block_pins())
            .filter(|(edge, pin)| *edge != pin.offset)
            .map(|(edge, pin)| (edge, pin.offset))
            .collect()
    }

    /// Effective symbol dimensions, allowing generic block scaling for bound
    /// library cells and the glyph of an imported ground.
    pub fn symbol_dimensions(&self) -> (i32, i32) {
        if let Some(cell) = &self.library_cell {
            if let Some(ports) = cell.interface() {
                return cell.generated_block(&ports).dimensions();
            }
            let pin_count = if cell.terminal_order.is_empty() {
                2
            } else {
                cell.terminal_order.len()
            };
            let rows = pin_count.div_ceil(2).max(2) as i32;
            let height = (rows * 20).max(40);
            return (60, height);
        }
        if self.kind == ComponentType::Ground
            && self.symbol_variant.is_none()
            && let Some((half_width, half_height)) = self.ground_glyph.half_extent()
        {
            return (2 * half_width.ceil() as i32, 2 * half_height.ceil() as i32);
        }
        self.kind.symbol_dimensions()
    }

    /// Transform a point from component-local coordinates to world coordinates
    ///
    /// Applies both mirror and rotation transforms in the correct order:
    /// 1. Apply mirror (about component origin)
    /// 2. Apply rotation (about component origin)
    ///
    /// This matches the standard EDA convention (Cadence Virtuoso, etc.)
    pub fn transform_point(&self, p: Point) -> Point {
        // Step 1: Apply mirror transforms
        let x = if self.mirror_h {
            p.x.saturating_neg()
        } else {
            p.x
        };
        let y = if self.mirror_v {
            p.y.saturating_neg()
        } else {
            p.y
        };
        let mirrored = Point::new(x, y);

        // Step 2: Apply rotation
        match self.rotation {
            Rotation::R0 => mirrored,
            Rotation::R90 => Point::new(mirrored.y.saturating_neg(), mirrored.x),
            Rotation::R180 => Point::new(mirrored.x.saturating_neg(), mirrored.y.saturating_neg()),
            Rotation::R270 => Point::new(mirrored.y, mirrored.x.saturating_neg()),
        }
    }

    /// [`transform_point`](Self::transform_point) for an offset off the
    /// grid, such as a point of drawn artwork.
    pub fn transform_offset(&self, (x, y): (f32, f32)) -> (f32, f32) {
        let x = if self.mirror_h { -x } else { x };
        let y = if self.mirror_v { -y } else { y };
        match self.rotation {
            Rotation::R0 => (x, y),
            Rotation::R90 => (-y, x),
            Rotation::R180 => (-x, -y),
            Rotation::R270 => (y, -x),
        }
    }

    /// Undoes [`transform_point`](Self::transform_point): where a point
    /// about the component lies in the component's own frame.
    pub fn untransform_point(&self, p: Point) -> Point {
        let turned = match self.rotation {
            Rotation::R0 => p,
            Rotation::R90 => Point::new(p.y, p.x.saturating_neg()),
            Rotation::R180 => Point::new(p.x.saturating_neg(), p.y.saturating_neg()),
            Rotation::R270 => Point::new(p.y.saturating_neg(), p.x),
        };
        Point::new(
            if self.mirror_h {
                turned.x.saturating_neg()
            } else {
                turned.x
            },
            if self.mirror_v {
                turned.y.saturating_neg()
            } else {
                turned.y
            },
        )
    }

    /// The artwork of the drawing this part was imported from, which it
    /// draws in place of RSpice's own symbol.
    pub fn source_symbol(&self) -> Option<&ResolvedCellSymbol> {
        self.source_symbol.as_deref()
    }

    /// Gives this part the artwork of the drawing it came from.
    pub fn set_source_symbol(&mut self, document: SymbolDocument) {
        self.source_symbol = Some(source_symbol(document));
        self.source_symbol_is_glyph = false;
    }

    /// Draws this part with RSpice's own glyph, shaped to the pins of the
    /// drawing it came from.
    pub fn set_glyph_at_source_pins(&mut self, document: SymbolDocument) {
        self.set_source_symbol(document);
        self.source_symbol_is_glyph = true;
    }

    /// Takes back whatever the drawing this part came from gave it to draw.
    pub fn clear_source_symbol(&mut self) {
        self.source_symbol = None;
        self.source_symbol_is_glyph = false;
    }

    /// Whether this part draws artwork its drawing brought with it, where
    /// RSpice has a symbol of its own for the kind of part it is.
    pub fn can_swap_to_rspice_symbol(&self) -> bool {
        self.kind != ComponentType::CellInstance
            && !self.source_symbol_is_glyph
            && self
                .source_symbol()
                .is_some_and(|symbol| !symbol.document().body.is_empty())
    }

    /// A text of its symbol as this part letters it: `{name}` stands for the
    /// part's name.
    pub fn symbol_text<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if text.contains("{name}") {
            Cow::Owned(text.replace("{name}", &self.name))
        } else {
            Cow::Borrowed(text)
        }
    }

    /// Whether this part's turn lays the texts of its symbol `document` on
    /// their side, or stands up those that read upward.
    fn turns_texts_of(&self, document: &SymbolDocument) -> bool {
        document.texts_turn && matches!(self.rotation, Rotation::R90 | Rotation::R270)
    }

    /// Which way a run of its symbol's lettering reads on this part, that
    /// reads `rotation` in the symbol `document`.
    pub fn symbol_text_reading(
        &self,
        document: &SymbolDocument,
        rotation: SymbolTextRotation,
    ) -> SymbolTextRotation {
        if self.turns_texts_of(document) {
            rotation.turned()
        } else {
            rotation
        }
    }

    /// How `pin`'s name hangs off its anchor on this part, whose symbol is
    /// `document`: reading from its own edge into the body, however the part
    /// is placed. A name the drawing placed itself reaches the way the
    /// drawing set it, turned with the part; one the drawing lettered on its
    /// side reads upward, unless a quarter turn of the part stands it
    /// upright. Where the symbol's texts turn with the part, such a turn lays
    /// a level name on its side. A name nobody placed keeps to its pin's row,
    /// which turns with the body.
    pub fn pin_name_hang(&self, document: &SymbolDocument, pin: &ResolvedSymbolPin) -> PinNameHang {
        let edge = |step: i32| match step.signum() {
            1 => TextEdge::Start,
            -1 => TextEdge::End,
            _ => TextEdge::Center,
        };
        let quarter_turn = matches!(self.rotation, Rotation::R90 | Rotation::R270);
        let turns_texts = self.turns_texts_of(document);
        let (reach, upward) = if let Some(at) = pin.name_at {
            let upward = if quarter_turn {
                !at.upward && turns_texts
            } else {
                at.upward
            };
            (self.transform_point(at.reach), upward)
        } else {
            let step = self.transform_point(crate::symbol_generation::inward_step(pin.side));
            // Texts that turn with the part follow the pin's own line. A generated
            // body reserves a row for each pin instead: turn the row with the body,
            // or a long name will run across adjacent pins.
            let upward = if turns_texts {
                step.y != 0
            } else {
                quarter_turn
            };
            (step, upward)
        };
        // A run read upward goes up the page, and its feet are on the right.
        let (along, across) = if upward {
            (-reach.y, reach.x)
        } else {
            (reach.x, reach.y)
        };
        PinNameHang {
            horizontal: edge(along),
            vertical: edge(across),
            upward,
        }
    }

    /// Whether a symbol document, not RSpice's symbol for the part's kind,
    /// draws this part: a library cell, or a part that keeps the artwork of
    /// the drawing it came from.
    pub fn is_drawn_from_a_symbol_document(&self) -> bool {
        self.kind == ComponentType::CellInstance || self.source_symbol.is_some()
    }

    fn source_pin_offset(&self, name: &str) -> Option<Point> {
        let symbol = self.source_symbol.as_ref()?;
        symbol
            .connectable_pins()
            .find(|pin| pin.name == name)
            .map(|pin| symbol.effective_pin_offset(pin))
    }

    /// Get the bounding box of this component in grid coordinates
    ///
    /// Returns (min_x, min_y, max_x, max_y) representing the
    /// footprint of the component symbol, matching the actual rendered size.
    pub fn bounding_box(&self) -> (i32, i32, i32, i32) {
        if let Some(symbol) = &self.source_symbol
            && let Some((low, high)) = symbol.document().drawn_body_bounds()
        {
            let (a, b) = (self.transform_point(low), self.transform_point(high));
            return (
                self.pos.x + a.x.min(b.x),
                self.pos.y + a.y.min(b.y),
                self.pos.x + a.x.max(b.x),
                self.pos.y + a.y.max(b.y),
            );
        }
        // Use actual symbol dimensions for accurate hit detection
        let (width, height) = self.symbol_dimensions();
        let half_w = width / 2;
        let half_h = height / 2;

        // Swap dimensions if rotated 90 or 270 degrees
        let (hw, hh) = if self.rotation.is_vertical() {
            (half_h, half_w)
        } else {
            (half_w, half_h)
        };

        (
            self.pos.x - hw,
            self.pos.y - hh,
            self.pos.x + hw,
            self.pos.y + hh,
        )
    }

    /// Check if a grid point is within this component's bounding box
    pub fn contains_point(&self, p: Point) -> bool {
        let (min_x, min_y, max_x, max_y) = self.bounding_box();
        p.x >= min_x && p.x <= max_x && p.y >= min_y && p.y <= max_y
    }

    /// Get the SPICE netlist line for this component
    ///
    /// Note: This is a simplified version. Full netlist generation
    /// requires node connectivity information.
    pub fn spice_instance_name(&self) -> String {
        if self.name.is_empty() {
            format!("{}{}", self.kind.spice_prefix(), self.id)
        } else {
            self.name.clone()
        }
    }

    /// The drawn name under its device prefix: the reference the card carries.
    ///
    /// Names the deck derives from a card — a synthesized sense source, a
    /// generated model — build on this. The element itself is named by
    /// [`Component::written_element_name`], which differs from this where the
    /// deck writes the component as another element.
    pub fn emitted_instance_name(&self) -> String {
        rspice_vocabulary::hierarchy_path::written_instance_name(
            self.reference_prefix(),
            &self.spice_instance_name(),
        )
    }

    /// The device prefix the card's reference begins with. Model-bound
    /// library cells own their declared primitive prefix rather than the
    /// generic `X` prefix of ordinary hierarchical instances.
    fn reference_prefix(&self) -> &str {
        self.library_cell
            .as_ref()
            .filter(|binding| binding.netlist_template.is_some() || binding.is_executable_builtin())
            .and_then(LibraryCellInstance::effective_reference_prefix)
            .unwrap_or_else(|| self.kind.spice_prefix())
    }

    /// The letters a new name of this part starts with: the prefix it was
    /// placed with, else for a placed cell the letters its name starts with,
    /// else those of its kind. A number after them always makes a name
    /// [`Self::validate_reference_designator`] accepts. Empty for a part
    /// without a reference name.
    pub fn name_prefix(&self) -> String {
        let name = self.name.trim();
        let word = name
            .find(|character: char| !character.is_ascii_alphabetic())
            .map_or(name, |end| &name[..end]);
        let is_cell = self.kind == ComponentType::CellInstance;
        self.library_cell
            .as_ref()
            .and_then(LibraryCellInstance::effective_reference_prefix)
            .or_else(|| {
                (is_cell && (1..=MAX_REFERENCE_PREFIX).contains(&word.len())).then_some(word)
            })
            .filter(|prefix| {
                self.validate_reference_designator(&format!("{prefix}1"))
                    .is_ok()
            })
            .unwrap_or_else(|| self.reference_prefix())
            .to_ascii_uppercase()
    }

    /// Validate against the effective emitted device prefix.
    pub fn validate_reference_designator(&self, value: &str) -> Result<(), String> {
        let prefix = self.reference_prefix();
        if prefix.is_empty() {
            return Err(
                "This component type does not own a SPICE reference designator.".to_owned(),
            );
        }
        let suffix = match value.get(..prefix.len()) {
            Some(head) if head.eq_ignore_ascii_case(prefix) => &value[prefix.len()..],
            // The `X` of a cell instance names no device of its own, so `U1`
            // and `IC3` are as good as `X1`: the deck writes the `X` in front.
            _ if prefix.eq_ignore_ascii_case("X") => value,
            _ => {
                return Err(format!(
                    "{} designators must begin with `{prefix}`.",
                    self.kind_name()
                ));
            }
        };
        // An iterated designator such as `X<0:3>` asks one drawn instance to
        // stand for four. RSpice places instances one for one, so the name is
        // refused where it is typed rather than netlisted as a single instance
        // whose name the engine would then mangle.
        if suffix.contains(['<', '>', '[', ']']) {
            return Err(ITERATED_INSTANCE_REJECTION.to_owned());
        }
        if suffix.is_empty()
            || !suffix
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return Err(format!(
                "Enter `{prefix}` followed by one or more ASCII letters, digits, or underscores."
            ));
        }
        Ok(())
    }
}

/// A pin's name as the part's symbol writes it: a negative pin, such as a
/// source's, ends in a minus sign, not the hyphen its netlist name is spelled
/// with.
#[must_use]
pub fn pin_as_drawn(pin: &str) -> String {
    match pin.strip_suffix('-') {
        Some(stem) => format!("{stem}\u{2212}"),
        None => pin.to_owned(),
    }
}

/// The library model name an instance names, when it names one at all.
///
/// Which field carries the name is a property of the device, not of whoever
/// is asking: a BJT takes it from `model=` or, failing that, from its value
/// field, while a saturable inductor's value field is an inductance and only
/// an explicit `model=` names a core. A device with no library model — a
/// resistor, a source — answers `None`.
///
/// This lives beside `Component` because it reads nothing else. It was
/// duplicated byte-for-byte in the Design inspector and the Models workspace,
/// which is two places for one device table to drift apart.
#[must_use]
pub fn explicit_component_model(component: &Component) -> Option<String> {
    let params = crate::parameters::parse_params_string(&component.params);
    let parameter = params
        .get("model")
        .map(String::as_str)
        .map(str::trim)
        .filter(|model| !model.is_empty());
    let value = component.value.trim();
    match component.kind {
        ComponentType::NpnBjt
        | ComponentType::PnpBjt
        | ComponentType::NpnBjt4
        | ComponentType::PnpBjt4
        | ComponentType::NpnBjt5
        | ComponentType::PnpBjt5
        | ComponentType::VSwitch
        | ComponentType::ISwitch
        | ComponentType::Diode
        | ComponentType::Nmos
        | ComponentType::Pmos
        | ComponentType::NVdmos
        | ComponentType::PVdmos
        | ComponentType::NmosSoi
        | ComponentType::PmosSoi
        | ComponentType::Njfet
        | ComponentType::Pjfet
        | ComponentType::Nmesfet
        | ComponentType::Pmesfet
        | ComponentType::Memristor
        | ComponentType::LossyTransmissionLine
        | ComponentType::CoupledTransmissionLine => parameter
            .or((!value.is_empty()).then_some(value))
            .map(str::to_owned),
        // The saturable inductor's value field is the inductance, so only an
        // explicit `model=` parameter names a library core model.
        ComponentType::SaturableInductor | ComponentType::GenericSwitch => {
            parameter.map(str::to_owned)
        }
        // Only the card the instance was bound to: a parameter a module
        // happens to call `model` is the module's own.
        ComponentType::CellInstance => component
            .library_cell
            .as_ref()
            .and_then(|binding| binding.model_card.clone()),
        _ => None,
    }
}

/// The model a placed part letters where its symbol shows its model: the
/// card or model it is bound to, else the module its instance line names.
pub fn instance_model_name(component: &Component) -> Option<String> {
    explicit_component_model(component)
        .or_else(|| {
            component
                .library_cell
                .as_ref()
                .and_then(|binding| binding.module_name.clone())
        })
        .filter(|model| !model.trim().is_empty())
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::symbol::{SymbolDocument, SymbolPin};
    use rspice_design_model::port::{PortDirection, PortSpec};

    fn port(name: &str, direction: PortDirection) -> PortSpec {
        PortSpec {
            name: name.to_owned(),
            direction,
        }
    }

    #[test]
    fn resolved_instance_terminals_are_relative_to_symbol_origin() {
        let document = SymbolDocument {
            origin: Point::new(20, -10),
            pins: vec![SymbolPin::new(
                "OUT",
                PortDirection::Out,
                Some(Point::new(70, 20)),
            )],
            ..SymbolDocument::default()
        };
        let resolved = crate::resolved_symbol::ResolvedCellSymbol::from_authored_document(
            document,
            &[port("OUT", PortDirection::Out)],
        );
        let component = Component::new(8, ComponentType::CellInstance, Point::new(100, 50));

        let terminals = component.terminal_positions_resolved(Some(&resolved));

        assert_eq!(terminals, vec![("OUT".to_owned(), Point::new(150, 80))]);
    }

    #[test]
    fn model_bound_instance_uses_its_primitive_reference_prefix() {
        let mut binding = LibraryCellInstance::new("models", "nmos_18", "spice");
        binding.netlist_template = Some("M{name} {nodes} {model} {params}".to_owned());
        binding.reference_prefix = Some("M".to_owned());
        let component = Component::new(1, ComponentType::CellInstance, Point::origin())
            .with_library_cell(binding)
            .with_name_value("M17", "nmos_18");

        assert!(component.validate_reference_designator("M17").is_ok());
        assert!(component.validate_reference_designator("X17").is_err());
        assert!(component.validate_reference_designator("M").is_err());
    }

    #[test]
    fn a_new_name_starts_as_the_part_was_placed() {
        let cell = |prefix: Option<&str>, template: Option<&str>, name: &str| {
            let mut binding = LibraryCellInstance::new("work", "amp", "schematic");
            binding.reference_prefix = prefix.map(str::to_owned);
            binding.netlist_template = template.map(str::to_owned);
            Component::new(1, ComponentType::CellInstance, Point::origin())
                .with_library_cell(binding)
                .with_name_value(name, "amp")
        };
        let part =
            |kind, name: &str| Component::new(1, kind, Point::origin()).with_name_value(name, "1k");
        let card = Some("Q{name} {nodes} {model}");
        for (part, prefix) in [
            (cell(Some("U"), None, "amp_left"), "U"),
            (cell(Some("Q"), card, "Q4"), "Q"),
            (cell(None, None, "IC3"), "IC"),
            (cell(None, None, "X3"), "X"),
            (cell(None, None, "3rd"), "X"),
            (cell(None, None, "Preamplifier1"), "X"),
            (part(ComponentType::Resistor, "Rload"), "R"),
            (part(ComponentType::VoltageSource, "Vin"), "V"),
            (part(ComponentType::Ground, ""), ""),
        ] {
            assert_eq!(part.name_prefix(), prefix, "{}", part.name);
            if !prefix.is_empty() {
                let name = format!("{prefix}12");
                assert_eq!(part.validate_reference_designator(&name), Ok(()));
            }
        }
    }

    #[test]
    fn multiplicity_accepts_every_value_the_flattener_does() {
        assert_eq!(InstanceMultiplicity::parse("4").unwrap().value(), 4.0);
        assert_eq!(InstanceMultiplicity::parse(" 0.5 ").unwrap().value(), 0.5);
        assert_eq!(InstanceMultiplicity::new(4.0).unwrap().to_string(), "4");
        for refused in ["0", "-2", "inf", "nan", "2k", ""] {
            assert!(
                InstanceMultiplicity::parse(refused).is_err(),
                "unexpectedly accepted {refused:?}"
            );
        }
    }

    #[test]
    fn legacy_cell_instance_multiplicity_survives_as_a_typed_field() {
        let mut component = Component::new(5, ComponentType::CellInstance, Point::origin())
            .with_library_cell(LibraryCellInstance::new("work", "amp", "schematic"))
            .with_name_value("X5", "amp");
        component.params = "m=3 gain=2".to_owned();

        let mut persisted = serde_json::to_value(&component).expect("component encodes");
        persisted
            .as_object_mut()
            .expect("component encodes as an object")
            .remove("multiplicity");
        let loaded: Component = serde_json::from_value(persisted).expect("legacy component loads");

        assert_eq!(
            loaded.multiplicity.map(InstanceMultiplicity::value),
            Some(3.0)
        );
        assert_eq!(loaded.params, "gain=2");
    }

    #[test]
    fn a_bound_interface_reports_its_conductors_per_terminal() {
        let mut binding = LibraryCellInstance::new("work", "reg4", "schematic");
        binding.terminal_order = vec![
            "DATA[3:0]".to_owned(),
            "EN".to_owned(),
            "ADDR<0:2>".to_owned(),
        ];

        assert_eq!(binding.terminal_widths(), [4, 1, 3]);
        assert_eq!(binding.terminal_node_count(), 8);

        // A placement written before vectors existed carries scalar names, so
        // it reports one conductor per terminal without a migration.
        let legacy = LibraryCellInstance::new("work", "amp", "schematic");
        assert!(legacy.terminal_widths().is_empty());
        assert_eq!(legacy.terminal_node_count(), 0);
    }

    #[test]
    fn an_iterated_designator_is_refused_in_the_words_the_product_uses() {
        let instance = Component::new(9, ComponentType::CellInstance, Point::origin())
            .with_library_cell(LibraryCellInstance::new("work", "amp", "schematic"))
            .with_name_value("X9", "amp");

        for iterated in ["X<0:3>", "X[0:3]", "X0<3>"] {
            assert_eq!(
                instance.validate_reference_designator(iterated),
                Err(ITERATED_INSTANCE_REJECTION.to_owned()),
                "{iterated} was not refused as an iterated instance"
            );
        }
        assert!(instance.validate_reference_designator("X9").is_ok());
    }

    /// `U1` is what an integrated circuit is called on a drawing, and the
    /// deck writes `XU1`. A resistor drawn `C4` is still refused, because its
    /// first letter would name another device.
    #[test]
    fn a_cell_instance_takes_any_reference_a_device_keeps_its_letter() {
        let instance = Component::new(9, ComponentType::CellInstance, Point::origin())
            .with_library_cell(LibraryCellInstance::new("work", "amp", "schematic"))
            .with_name_value("U1", "amp");

        for name in ["U1", "IC3", "X9", "amp_2"] {
            assert_eq!(
                instance.validate_reference_designator(name),
                Ok(()),
                "{name}"
            );
        }
        assert_eq!(instance.emitted_instance_name(), "XU1");
        assert!(instance.validate_reference_designator("X").is_err());
        assert!(instance.validate_reference_designator("U 1").is_err());

        let resistor =
            Component::new(6, ComponentType::Resistor, Point::origin()).with_name_value("R6", "1k");
        assert!(resistor.validate_reference_designator("C4").is_err());
    }

    #[test]
    fn a_primitive_keeps_its_own_m_parameter_and_an_unusable_one_is_never_dropped() {
        let mut resistor =
            Component::new(6, ComponentType::Resistor, Point::origin()).with_name_value("R6", "1k");
        resistor.params = "m=2".to_owned();
        resistor.adopt_params_multiplicity();
        assert_eq!(resistor.params, "m=2");
        assert!(resistor.multiplicity.is_none());

        let mut instance = Component::new(7, ComponentType::CellInstance, Point::origin())
            .with_library_cell(LibraryCellInstance::new("work", "amp", "schematic"))
            .with_name_value("X7", "amp");
        instance.params = "m={copies}".to_owned();
        instance.adopt_params_multiplicity();
        assert_eq!(instance.params, "m={copies}");
        assert!(instance.multiplicity.is_none());
    }

    #[test]
    fn a_source_that_follows_nothing_writes_no_link_and_a_follower_keeps_its_own() {
        let source = Component::new(3, ComponentType::VoltageSourceSin, Point::origin())
            .with_name_value("V3", "0");
        let encoded = ron::ser::to_string(&source).expect("serialize");
        assert!(
            !encoded.contains("follows"),
            "a local source must not write the field: {encoded}"
        );
        let decoded: Component = ron::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, source);

        let mut follower = source;
        follower.follows = Some(crate::stimulus_library::definition::StimulusId::new());
        let encoded = ron::ser::to_string(&follower).expect("serialize");
        let decoded: Component = ron::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded.follows, follower.follows);
    }

    #[test]
    fn legacy_parameter_migrations_preserve_invalid_text_and_existing_typed_multiplicity() {
        for (kind, params) in [
            (ComponentType::CellInstance, "m=2 note='unterminated"),
            (ComponentType::CellInstance, "m=2 M=3"),
            (ComponentType::VoltageSourceSffm, "fs=1k note='unterminated"),
            (ComponentType::VoltageSourceSffm, "fs=1k FS=2k"),
        ] {
            let mut component = Component::new(1, kind, Point::origin());
            component.params = params.to_owned();
            let decoded: Component =
                ron::from_str(&ron::ser::to_string(&component).unwrap()).unwrap();
            assert_eq!(decoded.params, params);
            assert!(decoded.multiplicity.is_none());
        }
        let mut component = Component::new(1, ComponentType::CellInstance, Point::origin());
        component.params = "m=2".to_owned();
        component.multiplicity = Some(InstanceMultiplicity::parse("3").unwrap());
        let decoded: Component =
            serde_json::from_str(&serde_json::to_string(&component).unwrap()).unwrap();
        assert_eq!(decoded, component);
    }

    #[test]
    fn typed_multiplicity_round_trips_ron_and_reads_legacy_wrappers_without_losing_validation() {
        for value in [0.5, 3.0, 3.125, 1e100] {
            let multiplicity = InstanceMultiplicity::new(value).unwrap();
            let encoded = ron::ser::to_string(&multiplicity).unwrap();
            assert!(!encoded.starts_with('('));
            assert_eq!(
                ron::from_str::<InstanceMultiplicity>(&encoded).unwrap(),
                multiplicity
            );
            assert_eq!(
                ron::from_str::<InstanceMultiplicity>(&format!("({encoded})")).unwrap(),
                multiplicity
            );
            assert_eq!(
                ron::from_str::<InstanceMultiplicity>(&format!("InstanceMultiplicity({encoded})"))
                    .unwrap(),
                multiplicity
            );
        }
        for invalid in [
            "0.0",
            "-1.0",
            "inf",
            "NaN",
            "(0.0)",
            "(-1.0)",
            "(inf)",
            "(NaN)",
            "()",
            "(1.0,2.0)",
            "OtherMultiplicity(3.0)",
        ] {
            assert!(
                ron::from_str::<InstanceMultiplicity>(invalid).is_err(),
                "{invalid}"
            );
        }
        let mut component = Component::new(1, ComponentType::CellInstance, Point::origin());
        component.params = "m=2 note='a  b'".to_owned();
        component.multiplicity = Some(InstanceMultiplicity::new(3.0).unwrap());
        let encoded = ron::ser::to_string(&component).unwrap();
        assert!(encoded.contains("multiplicity:Some(3.0)"), "{encoded}");
        assert_eq!(ron::from_str::<Component>(&encoded).unwrap(), component);
        let legacy = encoded.replace("multiplicity:Some(3.0)", "multiplicity:Some((3.0))");
        assert_eq!(ron::from_str::<Component>(&legacy).unwrap(), component);
    }

    #[test]
    fn valid_parameter_migrations_preserve_raw_neighbors() {
        let mut instance = Component::new(1, ComponentType::CellInstance, Point::origin());
        instance.params = r#"note="a  b" m=2 off expr={a + f(b,c)}"#.to_owned();
        let decoded: Component = ron::from_str(&ron::ser::to_string(&instance).unwrap()).unwrap();
        assert_eq!(decoded.params, r#"note="a  b" off expr={a + f(b,c)}"#);
        assert_eq!(decoded.multiplicity.unwrap().value(), 2.0);
        let mut source = Component::new(2, ComponentType::VoltageSourceSffm, Point::origin());
        source.params = r#"note="a  b" fs=1k path='C:\my data'"#.to_owned();
        let decoded: Component = ron::from_str(&ron::ser::to_string(&source).unwrap()).unwrap();
        assert_eq!(decoded.params, r#"note="a  b" fm=1k path='C:\my data'"#);
    }

    #[test]
    fn an_sffm_card_authored_with_fs_loads_spelling_the_engine_name() {
        let mut authored = Component::new(1, ComponentType::VoltageSourceSffm, Point::origin())
            .with_name_value("V1", "0");
        authored.params = "fc=1Meg fs=1k mdi=2".to_owned();
        let legacy: Component =
            ron::from_str(&ron::ser::to_string(&authored).expect("serialize")).expect("decode");

        let mut current = Component::new(1, ComponentType::VoltageSourceSffm, Point::origin())
            .with_name_value("V1", "0");
        current.params = "fc=1Meg fm=1k mdi=2".to_owned();

        assert_eq!(legacy.params, "fc=1Meg fm=1k mdi=2");
        assert_eq!(legacy, current);
    }

    #[test]
    fn an_explicit_fm_wins_over_a_legacy_fs_beside_it() {
        let mut authored = Component::new(1, ComponentType::CurrentSourceSffm, Point::origin())
            .with_name_value("I1", "0");
        authored.params = "fm=2k fs=1k".to_owned();
        let decoded: Component =
            ron::from_str(&ron::ser::to_string(&authored).expect("serialize")).expect("decode");

        assert_eq!(decoded.params, "fm=2k");
    }

    #[test]
    fn the_fs_alias_is_read_only_on_the_family_that_had_the_disagreement() {
        let mut sample = Component::new(1, ComponentType::VoltageSourcePwlFile, Point::origin())
            .with_name_value("V1", "rate.csv");
        sample.params = "fs=48k".to_owned();
        let decoded: Component =
            ron::from_str(&ron::ser::to_string(&sample).expect("serialize")).expect("decode");

        assert_eq!(decoded.params, "fs=48k");
    }
}
