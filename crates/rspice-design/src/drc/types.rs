//! Violation severities, kinds, and locations.

use serde::{Deserialize, Serialize};

use rspice_design_model::Point;
use rspice_design_model::cell_view::CellViewRef;
use rspice_vocabulary::hierarchy_path::InstancePath;

use crate::schematic::component::ModelRequirement;

/// Severity level for DRC violations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum DrcSeverity {
    /// The rule is switched off: the checker reports none of its findings,
    /// so nothing is listed, counted or marked. A level a deck sets a rule
    /// to, never one a finding carries; Virtuoso calls it ignored, KiCad
    /// Ignore.
    Off,
    /// Informational note (won't affect simulation)
    Info,
    /// Warning (may affect simulation results)
    Warning,
    /// Error (will likely cause simulation failure)
    Error,
    /// Critical error (simulation cannot proceed)
    Critical,
}

impl DrcSeverity {
    /// Every level a rule can be set to, weakest first: off, then each
    /// severity it can be reported at.
    ///
    /// Declared so a surface offering the choice offers all of it: a rule deck
    /// that could only promote, because the control listed three of the four,
    /// would be a deck a team cannot use to demote a finding they have
    /// reviewed and accepted.
    pub const ALL: [Self; 5] = [
        Self::Off,
        Self::Info,
        Self::Warning,
        Self::Error,
        Self::Critical,
    ];

    /// Get display name
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Info => "Info",
            Self::Warning => "Warning",
            Self::Error => "Error",
            Self::Critical => "Critical",
        }
    }
}

/// Which part of the design a rule reads.
///
/// The same grouping the violation types are declared in, named so a surface
/// listing every rule can band them instead of printing twenty-eight rows in
/// one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DrcRuleCategory {
    Connectivity,
    Electrical,
    Hierarchy,
    Naming,
    Component,
    SymbolContract,
}

impl DrcRuleCategory {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Connectivity => "Connectivity",
            Self::Electrical => "Electrical",
            Self::Hierarchy => "Hierarchy",
            Self::Naming => "Naming",
            Self::Component => "Components",
            Self::SymbolContract => "Symbol contract",
        }
    }
}

/// Type of DRC violation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum DrcViolationType {
    //-------------------------------------------------------------------------
    // Connectivity Issues
    //-------------------------------------------------------------------------
    /// Node with only one connection (floating)
    FloatingNode,
    /// An unattached terminal no interface classified: a passive leg, a
    /// primitive device terminal, or a pin declared `inout`.
    ///
    /// Three findings cover an unattached terminal, and this is the one that
    /// claims nothing about direction. It keeps its name because that is what
    /// every surface already asks for when it means "an open terminal nobody
    /// declared anything about".
    UnconnectedPin,
    /// A pin the bound cell interface declares an input or a supply, which no
    /// conductor reaches: nothing drives it, or nothing feeds its rail.
    UndrivenInput,
    /// A pin the bound cell interface declares an output — or an independent
    /// voltage source's `+` terminal — which no conductor reaches: it drives
    /// nothing.
    UnloadedOutput,
    /// A pin the author marked no-connect, meant to stay open, that a
    /// conductor, a net label, a bus or another pin reaches.
    ConnectedNoConnect,
    /// Net label with no matching connections
    OrphanNetLabel,
    /// Wire segment not connected to anything
    DanglingWire,
    /// Bus geometry or declaration is structurally invalid.
    MalformedBus,
    /// Bus has no typed declaration.
    UnnamedBus,
    /// Connected bus declarations or a tap selector disagree.
    BusRangeConflict,
    /// Bus tap does not terminate on its required target kind.
    DanglingBusTap,
    /// Scalar and vector connectivity are mixed at a bus tap.
    MixedBusTap,
    /// More than one output drives the same typed scalar bus member.
    DuplicateBusMemberDriver,
    /// A vector port, pin, or instance terminal meets a bus that declares a
    /// different set of conductors.
    VectorWidthMismatch,
    /// An off-sheet connector's name is declared on only one sheet.
    OffSheetConnectorWithoutPartner,
    /// A net label, pin or bus-tap end sits exactly where two wires cross
    /// with no junction, so it does not say which wire it joins.
    AmbiguousCrossing,
    /// A net label has the name of a supply on the same drawing and is not
    /// on its net.
    SupplyNamedLabel,

    //-------------------------------------------------------------------------
    // Electrical Issues
    //-------------------------------------------------------------------------
    /// Multiple hierarchy-declared output pins on the same net.
    ShortedOutputs,
    /// Missing ground/reference node
    MissingGround,
    /// Independent voltage sources that close a loop among themselves, which
    /// leaves the loop's current undetermined.
    SourceToSource,
    /// One wire runs through both pins of a two-terminal part, so the part
    /// is shorted out of the circuit.
    ShortedPart,
    /// An interface pin wired to another pin of the cell, or to ground, inside
    /// the cell: a placed copy could not connect it.
    TiedInterfacePin,
    /// Two different names are written on one net, or a name on ground.
    JoinedNetNames,
    /// A node that joins declared inputs and nothing that drives them.
    UndrivenNet,
    /// A global is wired to ground or to a pin of the cell in one cellview,
    /// while the rest of the design uses it apart from that net.
    SplitGlobalNet,
    /// A supply symbol names a net that nothing in the design drives.
    SupplyWithoutSource,

    //-------------------------------------------------------------------------
    // Hierarchy Issues
    //-------------------------------------------------------------------------
    /// A cellview reaches itself through its own instances, directly or
    /// through other cellviews. The design has no finite expansion, so nothing
    /// below the repeated occurrence is checked.
    RecursiveInstantiation,
    /// A schematic in one of the project's own libraries that the walk from
    /// the simulation root, under its configuration, never reaches. Only a
    /// check of the whole design can say so.
    UnusedCellView,

    //-------------------------------------------------------------------------
    // Naming Issues
    //-------------------------------------------------------------------------
    /// Duplicate component reference designator
    DuplicateName,
    /// Empty component name
    EmptyName,
    /// Invalid characters in name
    InvalidName,
    /// Two authored net names that differ only by ASCII case. The deck folds
    /// them into one node, so the drawing shows a net the simulation does not
    /// have.
    CaseCollidingNetNames,

    //-------------------------------------------------------------------------
    // Component Issues
    //-------------------------------------------------------------------------
    /// Component with missing required parameter
    MissingParameter,
    /// Component value out of expected range
    ValueOutOfRange,
    /// A part's setting its own contract refuses, so the deck writes no card
    /// for it: an electronic load's resistance at or below zero.
    RefusedSetting,
    /// A line of a SPICE directive note the netlist cannot take, so the run is
    /// refused.
    RefusedDirective,
    /// Unknown component type
    UnknownComponent,
    /// An instance names another instance — a current-controlled source its
    /// controlling element — by a reference that names no single instance of
    /// its cellview, so the deck has no element to write for it.
    UnresolvedReference,
    /// A part that names no model where the standard SPICE defaults would
    /// misdescribe it: a zener, Schottky, LED or tunnel diode, or a
    /// self-heating transistor. The deck cannot carry it.
    MissingModel,
    /// Parts placed from a model file that connect their pins in the order
    /// the subcircuit took them when they were placed, where the subcircuit
    /// a run reads now takes them in another: the test reads another section
    /// of the file, or the file changed. The deck writes the pins in the
    /// placed order.
    PinOrderChanged,

    //-------------------------------------------------------------------------
    // Symbol Contract Issues
    //-------------------------------------------------------------------------
    /// Symbol pin required by the cell interface has no terminal location.
    SymbolUnplacedPin,
    /// Symbol pin the cell's interface (its schematic, compiled module or
    /// bound model) does not declare.
    SymbolOrphanedPin,
    /// Symbol pin terminal is not on the required terminal grid.
    SymbolPinOffGrid,
    /// Symbol pin terminal is where another pin's is.
    SymbolOverlappingPin,
    /// Symbol is bound to the model of a different cell.
    SymbolModelFamily,
}

impl DrcViolationType {
    /// Every rule the checker can report, in the order they are declared.
    ///
    /// Declaration order groups the rules by [`Self::category`], so a surface
    /// walking this list in order can band each run without sorting it.
    /// The array's fixed length does not make it exhaustive — a variant added
    /// to the enum and not here still compiles — so a test in `rules` holds it
    /// to the variants serde's derive declares.
    pub const ALL: [Self; 45] = [
        Self::FloatingNode,
        Self::UnconnectedPin,
        Self::UndrivenInput,
        Self::UnloadedOutput,
        Self::ConnectedNoConnect,
        Self::OrphanNetLabel,
        Self::DanglingWire,
        Self::MalformedBus,
        Self::UnnamedBus,
        Self::BusRangeConflict,
        Self::DanglingBusTap,
        Self::MixedBusTap,
        Self::DuplicateBusMemberDriver,
        Self::VectorWidthMismatch,
        Self::OffSheetConnectorWithoutPartner,
        Self::AmbiguousCrossing,
        Self::SupplyNamedLabel,
        Self::ShortedOutputs,
        Self::MissingGround,
        Self::SourceToSource,
        Self::ShortedPart,
        Self::TiedInterfacePin,
        Self::JoinedNetNames,
        Self::UndrivenNet,
        Self::SplitGlobalNet,
        Self::SupplyWithoutSource,
        Self::RecursiveInstantiation,
        Self::UnusedCellView,
        Self::DuplicateName,
        Self::EmptyName,
        Self::InvalidName,
        Self::CaseCollidingNetNames,
        Self::MissingParameter,
        Self::ValueOutOfRange,
        Self::RefusedSetting,
        Self::RefusedDirective,
        Self::UnknownComponent,
        Self::UnresolvedReference,
        Self::MissingModel,
        Self::PinOrderChanged,
        Self::SymbolUnplacedPin,
        Self::SymbolOrphanedPin,
        Self::SymbolPinOffGrid,
        Self::SymbolOverlappingPin,
        Self::SymbolModelFamily,
    ];

    /// The part of the design this rule reads.
    pub const fn category(&self) -> DrcRuleCategory {
        match self {
            Self::FloatingNode
            | Self::UnconnectedPin
            | Self::UndrivenInput
            | Self::UnloadedOutput
            | Self::ConnectedNoConnect
            | Self::OrphanNetLabel
            | Self::DanglingWire
            | Self::MalformedBus
            | Self::UnnamedBus
            | Self::BusRangeConflict
            | Self::DanglingBusTap
            | Self::MixedBusTap
            | Self::DuplicateBusMemberDriver
            | Self::VectorWidthMismatch
            | Self::OffSheetConnectorWithoutPartner
            | Self::AmbiguousCrossing
            | Self::SupplyNamedLabel => DrcRuleCategory::Connectivity,
            Self::ShortedOutputs
            | Self::MissingGround
            | Self::SourceToSource
            | Self::ShortedPart
            | Self::TiedInterfacePin
            | Self::JoinedNetNames
            | Self::UndrivenNet
            | Self::SplitGlobalNet
            | Self::SupplyWithoutSource => DrcRuleCategory::Electrical,
            Self::RecursiveInstantiation | Self::UnusedCellView => DrcRuleCategory::Hierarchy,
            Self::DuplicateName
            | Self::EmptyName
            | Self::InvalidName
            | Self::CaseCollidingNetNames => DrcRuleCategory::Naming,
            Self::MissingParameter
            | Self::ValueOutOfRange
            | Self::RefusedSetting
            | Self::RefusedDirective
            | Self::UnknownComponent
            | Self::UnresolvedReference
            | Self::MissingModel
            | Self::PinOrderChanged => DrcRuleCategory::Component,
            Self::SymbolUnplacedPin
            | Self::SymbolOrphanedPin
            | Self::SymbolPinOffGrid
            | Self::SymbolOverlappingPin
            | Self::SymbolModelFamily => DrcRuleCategory::SymbolContract,
        }
    }

    /// Get the default severity for this violation type, from its entry in
    /// the rule table, where the reason for each one is written.
    ///
    /// A finding on an emitted instance the deck cannot write is reported no
    /// lower than its floor for such an instance; see
    /// [`Self::severity_for_instance`].
    pub const fn default_severity(&self) -> DrcSeverity {
        self.rule().default_severity
    }

    /// The severity this violation type carries on one emitted instance when
    /// the project's deck says nothing.
    ///
    /// `written` says whether the deck still writes the instance. A run that
    /// will not start is an error, not a note: an instance the netlist cannot
    /// carry — a cell instance whose reference is not a path segment, or whose
    /// master resolves to nothing — refuses the run. An instance the netlister
    /// writes under a name it chose still runs, and the results carry that
    /// name, so the finding is reported at the rule's default, a warning the
    /// author has to see.
    pub fn severity_for_instance(&self, written: bool) -> DrcSeverity {
        self.default_severity()
            .max(self.floor_for_instance(written))
    }

    /// The lowest severity a finding of this type on one emitted instance is
    /// reported at, whatever the project's deck sets.
    ///
    /// The deck's own floor where the deck still writes the instance; where it
    /// cannot, the rule's floor for an unwritten instance, which is an error
    /// for every rule whose finding there refuses the run. Holding only those
    /// findings there, rather than every finding of the rule, is what lets a
    /// deck lower the warning on an instance the netlister renamed without
    /// letting through one it cannot write.
    pub fn floor_for_instance(&self, written: bool) -> DrcSeverity {
        let floor = self.rule().floor;
        if written {
            floor.deck
        } else {
            floor.unwritten_instance
        }
    }

    /// Get a description of this violation type
    pub fn description(&self) -> &'static str {
        match self {
            Self::FloatingNode => "Node has only one connection",
            Self::UnconnectedPin => "Component pin is not connected",
            Self::UndrivenInput => "Declared input pin has no driver",
            Self::UnloadedOutput => "Declared output pin drives nothing",
            Self::ConnectedNoConnect => "Pin marked no-connect is connected",
            Self::OrphanNetLabel => "Net label has no connections",
            Self::DanglingWire => "Wire segment is not connected to anything",
            Self::MalformedBus => "Bus geometry or declaration is malformed",
            Self::UnnamedBus => "Bus has no typed declaration",
            Self::BusRangeConflict => "Connected bus ranges or selectors are incompatible",
            Self::DanglingBusTap => "Bus tap is not connected",
            Self::MixedBusTap => "Bus tap mixes scalar and vector connectivity",
            Self::DuplicateBusMemberDriver => "Typed bus member has multiple output drivers",
            Self::VectorWidthMismatch => "Vector connection widths disagree",
            Self::OffSheetConnectorWithoutPartner => {
                "Off-sheet connector has no partner on another sheet"
            }
            Self::AmbiguousCrossing => "Label, pin or bus tap on an unmarked wire crossing",
            Self::SupplyNamedLabel => "Label has the name of a supply it is not connected to",
            Self::ShortedOutputs => "Multiple logic outputs connected to the same net",
            Self::UndrivenNet => "Net joins declared inputs and nothing drives it",
            Self::SplitGlobalNet => "Global net is wired to another net in only one cellview",
            Self::SupplyWithoutSource => "Supply has no source and runs at 0 V",
            Self::RecursiveInstantiation => "Cellview reaches itself through its instances",
            Self::UnusedCellView => "Cellview is not reached from the simulation root",
            Self::MissingGround => "Circuit has no ground reference (node 0)",
            Self::SourceToSource => "Voltage sources form a closed loop",
            Self::ShortedPart => "One wire runs through both pins of a part",
            Self::TiedInterfacePin => "Interface pin is wired to another pin or to ground",
            Self::JoinedNetNames => "Two names are written on one net",
            Self::DuplicateName => "Multiple components have the same name",
            Self::EmptyName => "Component has no reference designator",
            Self::InvalidName => "Component name contains invalid characters",
            Self::CaseCollidingNetNames => "Two net names differ only by case",
            Self::MissingParameter => "Required component parameter is missing",
            Self::ValueOutOfRange => "Component value is outside expected range",
            Self::RefusedSetting => "Part's setting is one it cannot run with",
            Self::RefusedDirective => "Directive note has a line the netlist cannot take",
            Self::UnknownComponent => "Component type is not recognized",
            Self::UnresolvedReference => "Instance reference names no single instance",
            Self::MissingModel => "Part needs a model and has none",
            Self::PinOrderChanged => "Part connects its pins in another order than its subcircuit",
            Self::SymbolUnplacedPin => "Symbol pin is not placed",
            Self::SymbolOrphanedPin => "Symbol pin is not in the cell's interface",
            Self::SymbolPinOffGrid => "Symbol pin is off the terminal grid",
            Self::SymbolOverlappingPin => "Symbol pin sits on another pin",
            Self::SymbolModelFamily => "Symbol is bound to another cell's model",
        }
    }

    /// Get suggested fix for this violation
    pub fn suggested_fix(&self) -> &'static str {
        match self {
            Self::FloatingNode => "Connect the node to another component or remove it",
            Self::UnconnectedPin => "Connect this pin, or mark it no-connect if it stays open",
            Self::UndrivenInput => {
                "Connect a driver to this input, or declare the pin bidirectional"
            }
            Self::UnloadedOutput => "Connect this output or verify that it is intentionally open",
            Self::ConnectedNoConnect => "Remove the connection, or clear the pin's no-connect mark",
            Self::OrphanNetLabel => "Connect wires to both ends of the net or remove the label",
            Self::DanglingWire => "Complete the wire connection or delete the segment",
            Self::MalformedBus => "Repair or redraw the invalid bus geometry and declaration",
            Self::UnnamedBus => "Assign a valid bus name and range",
            Self::BusRangeConflict => "Make connected bus declarations and tap ranges identical",
            Self::DanglingBusTap => {
                "Draw a wire from the open end of the tap, or a bus if it taps several bits"
            }
            Self::MixedBusTap => "Separate scalar wires from vector bus connectivity",
            Self::DuplicateBusMemberDriver => "Leave only one output driver on this bus member",
            Self::VectorWidthMismatch => {
                "Declare as many bits on both ends, or tap an explicit slice of the bus"
            }
            Self::OffSheetConnectorWithoutPartner => {
                "Place the matching connector on the other sheet, or make this an ordinary net label"
            }
            Self::AmbiguousCrossing => {
                "Place a junction to join the crossing wires, or move it onto one wire"
            }
            Self::SupplyNamedLabel => {
                "Make the label a supply symbol to connect it, or give its net another name"
            }
            Self::ShortedOutputs => "Leave only one declared output driver on the net",
            Self::UndrivenNet => {
                "Connect a driver to the net, or declare one of its pins an output"
            }
            Self::SplitGlobalNet => {
                "Take the connection away, or make the two nets one in the whole design"
            }
            Self::SupplyWithoutSource => {
                "Place a voltage source between the supply and ground, or connect the supply to \
                 what drives it"
            }
            Self::RecursiveInstantiation => {
                "Remove the instance that reaches its own cellview, or bind it to another view"
            }
            Self::UnusedCellView => {
                "Instantiate the cellview, delete it, or move it to a reference library"
            }
            Self::MissingGround => "Add a ground symbol (GND) to the circuit",
            Self::SourceToSource => {
                "Put a series element in the loop, or remove one of its sources"
            }
            Self::ShortedPart => "Break the wire between the pins, or move the part off it",
            Self::JoinedNetNames => {
                "Take the connection between the two names away, or remove one of the names"
            }
            Self::TiedInterfacePin => {
                "Separate the pin from the other pin or from ground, or remove it"
            }
            Self::DuplicateName => "Rename components to have unique identifiers",
            Self::EmptyName => "Assign a reference designator to the component",
            Self::InvalidName => "Use only alphanumeric characters and underscores",
            Self::CaseCollidingNetNames => {
                "Spell both names the same way, or rename one of the two nets"
            }
            Self::MissingParameter => "Set the required parameter value",
            Self::ValueOutOfRange => "Check the parameter value is within valid range",
            Self::RefusedSetting => "Correct the setting in the part's properties",
            Self::RefusedDirective => "Open the note and correct or delete the line",
            Self::UnknownComponent => "Check the component type or define the model",
            Self::UnresolvedReference => "Name exactly one instance of this cellview",
            Self::MissingModel => "Choose a model in the inspector",
            Self::PinOrderChanged => {
                "Place the part again, or read a section that takes its pins in the order it was \
                 placed with"
            }
            Self::SymbolUnplacedPin => "Place the symbol pin on the terminal grid",
            Self::SymbolOrphanedPin => {
                "Click the finding to select the pin and press Delete, or declare the port where \
                 the interface is read from"
            }
            Self::SymbolPinOffGrid => "Move the symbol pin onto the terminal grid",
            Self::SymbolOverlappingPin => {
                "Click the finding to select the pin and press Delete, or drag it off the other pin"
            }
            Self::SymbolModelFamily => "Bind the symbol to this cell's model",
        }
    }
}

//=============================================================================
// DRC Violation
//=============================================================================

/// A single DRC violation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DrcViolation {
    /// Unique identifier for this violation
    pub id: usize,
    /// Type of violation
    pub violation_type: DrcViolationType,
    /// Severity level
    pub severity: DrcSeverity,
    /// Human-readable message
    pub message: String,
    /// Location in schematic (component ID, wire ID, or coordinates)
    pub location: DrcLocation,
    /// Every other object the finding involves: each source in a loop, each
    /// instance carrying a duplicated name, each output on a shorted net.
    /// What they are called is read off these, by [`Self::related_items`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related: Vec<DrcRelated>,
    /// The waiver that covers this finding, where one does. A waived finding
    /// is still reported, at its own severity; it does not count against the
    /// design. Stated by the check from the waivers its configuration
    /// carries — see [`super::CheckWaivers::apply`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiver: Option<super::DrcWaiver>,
    /// The kind of part a Missing model finding is about: every part it
    /// names is one, and each kind is its own finding, since each needs a
    /// model of its own. `None` for every other finding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_required: Option<crate::schematic::component::ModelRequirement>,
    /// In how many placed copies of the drawing it is in the finding stands,
    /// as its message says it, where that is more than one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copies: Option<String>,
}

impl DrcViolation {
    /// Create a new violation
    pub fn new(
        id: usize,
        violation_type: DrcViolationType,
        message: impl Into<String>,
        location: DrcLocation,
    ) -> Self {
        Self {
            id,
            severity: violation_type.default_severity(),
            violation_type,
            message: message.into(),
            location,
            related: Vec::new(),
            waiver: None,
            model_required: None,
            copies: None,
        }
    }

    /// Whether this finding counts against the design: it is not waived.
    pub const fn counts(&self) -> bool {
        self.waiver.is_none()
    }

    /// State the other objects this finding involves.
    pub fn with_related(mut self, related: Vec<DrcRelated>) -> Self {
        self.related = related;
        self
    }

    /// State the kind of part a Missing model finding is about.
    pub fn about_parts_needing(mut self, requirement: ModelRequirement) -> Self {
        self.model_required = Some(requirement);
        self
    }

    /// The kind of part this finding says needs a model, and how many such
    /// parts it names: the one it is located at and each one beside it.
    pub fn parts_needing_model(&self) -> Option<(ModelRequirement, usize)> {
        self.model_required
            .map(|requirement| (requirement, self.related.len() + 1))
    }

    /// What the reader is told to do about this finding: its rule's
    /// suggested fix, except where the finding names parts that need a
    /// model, which says why their kind needs one and which action reaches
    /// them, and where it states several open pins of a part.
    pub fn suggested_fix(&self) -> String {
        match self.parts_needing_model() {
            Some((requirement, parts)) => missing_model_advice(requirement, parts),
            None if self.open_pins().len() > 1 => {
                "Wire the pins, or mark no-connect those that are meant to stay open".to_owned()
            }
            None => self.violation_type.suggested_fix().to_owned(),
        }
    }

    /// What each object the finding involves is called, in order.
    ///
    /// Read off where each one is rather than kept beside it, so a name can
    /// never disagree with the place a reader is taken to.
    pub fn related_items(&self) -> Vec<String> {
        let within = self.naming_scope();
        self.related
            .iter()
            .map(|related| related.location.object_name(within))
            .collect()
    }

    /// What one object this finding involves is called, as
    /// [`Self::related_items`] calls it.
    pub fn related_name(&self, related: &DrcRelated) -> String {
        related.location.object_name(self.naming_scope())
    }

    /// The occurrence the objects this finding involves are named within.
    ///
    /// A finding about one cellview, stated at an occurrence of it, involves
    /// objects of that cellview only, and names them as the cellview draws
    /// them, as its message does. A finding that spans occurrences names
    /// each object by its instance path, as its message does.
    fn naming_scope(&self) -> Option<&InstancePath> {
        let DrcLocation::InsideInstance { path, .. } = &self.location else {
            return None;
        };
        self.related
            .iter()
            .all(|related| {
                matches!(
                    &related.location,
                    DrcLocation::InsideInstance { path: within, .. } if within == path
                )
            })
            .then_some(path)
    }

    /// Re-base this finding's severity on the instance that raised it.
    ///
    /// `written` says whether the deck still writes that instance. Severity
    /// stays a property of the finding rather than of its type alone, because
    /// a naming or binding failure stops a run only where it costs the deck
    /// the instance: see [`DrcViolationType::severity_for_instance`]. A
    /// project's configured override is applied after this and wins, down to
    /// [`DrcViolationType::floor_for_instance`] and no further.
    pub fn with_instance_severity(mut self, written: bool) -> Self {
        self.severity = self.violation_type.severity_for_instance(written);
        self
    }
}

/// What a Missing model finding about `parts` parts of `requirement`'s kind
/// states as one row: "Zener diode D2 has no model, so the design cannot
/// run." for one part, named `first`, and "120 zener diodes have no model,
/// so the design cannot run." for several.
pub(super) fn missing_model_message(
    requirement: ModelRequirement,
    parts: usize,
    first: &str,
) -> String {
    if parts == 1 {
        let name = requirement.singular();
        let mut chars = name.chars();
        let name = chars
            .next()
            .map(|initial| initial.to_uppercase().chain(chars).collect::<String>())
            .unwrap_or_default();
        format!("{name} {first} has no model, so the design cannot run.")
    } else {
        format!(
            "{} have no model, so the design cannot run.",
            requirement.counted(parts)
        )
    }
}

/// What the finding's tooltip tells the reader about `parts` parts of
/// `requirement`'s kind that have no model: why the kind needs one, and how
/// to give them one from the finding's menu — Choose model…, or Add model
/// file… where no model file of the project holds one.
fn missing_model_advice(requirement: ModelRequirement, parts: usize) -> String {
    let reach = if parts == 1 {
        "Right-click this finding and press Choose model… to give it one, or Add model file… \
         if no model file of the project holds one."
    } else {
        "Right-click this finding and press Choose model… to give one model to them all at \
         once, or Add model file… if no model file of the project holds one."
    };
    format!("{} {reach}", requirement.need())
}

/// One object a finding involves besides the one it is located at.
///
/// A loop is every source in it and a duplicated name every instance that
/// carries it, while the finding is stated at one place. Each other object is
/// named by where it is, in the same vocabulary a finding is located in, so a
/// reader can be taken to it and the canvas can mark it.
///
/// What a finding involves is how it is shown, not what it is: neither its
/// identity nor a waiver of it is keyed by these.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DrcRelated {
    /// Where the object is. A finding stated inside an instance states the
    /// objects it involves there too.
    pub location: DrcLocation,
    /// What the object is to the finding.
    pub relation: DrcRelation,
}

impl DrcRelated {
    pub fn new(location: DrcLocation, relation: DrcRelation) -> Self {
        Self { location, relation }
    }
}

/// What an object a finding involves is to that finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DrcRelation {
    /// A voltage source the loop runs through.
    LoopSource,
    /// Another instance the deck writes under the finding's name, which is
    /// carried as the deck spells it.
    SameName(String),
    /// A declared output on the net.
    Output,
    /// A declared input on the net.
    Input,
    /// A terminal on the node.
    OnNode,
    /// The authored name the finding's name differs from only by case.
    OtherSpelling,
    /// An instance the reference answers to, one of several.
    Candidate,
    /// A wire that runs through both pins of the part.
    ShortingWire,
    /// A wire that crosses another there, with no junction to join them.
    CrossingWire,
    /// The label or port whose name the net took.
    NetName,
    /// A ground symbol or ground label that makes the net node 0.
    GroundTie,
    /// A bus whose declaration the finding's bus or tap disagrees with.
    ConflictingBus,
    /// Geometry a tap ends on that is the wrong kind for it: a bus under a
    /// scalar tap, a wire under a multi-bit one.
    TapLanding,
    /// Another part that names no model either.
    NoModel,
    /// Another part placed with the same order of pins.
    SamePinOrder,
    /// Another pin of the part that nothing is wired to.
    OpenPin,
}

impl DrcRelation {
    /// What the object is to its finding, as a reader is told it beside the
    /// object's name: `V1 · source in the loop`.
    pub fn describe(&self) -> String {
        match self {
            Self::LoopSource => "source in the loop".to_owned(),
            Self::SameName(written) => format!("also named {written}"),
            Self::Output => "output on the net".to_owned(),
            Self::Input => "input on the net".to_owned(),
            Self::OnNode => "on the node".to_owned(),
            Self::OtherSpelling => "same name, other case".to_owned(),
            Self::Candidate => "answers to the reference".to_owned(),
            Self::ShortingWire => "runs through both pins".to_owned(),
            Self::CrossingWire => "crosses without a junction".to_owned(),
            Self::NetName => "names the net".to_owned(),
            Self::GroundTie => "ties it to ground".to_owned(),
            Self::ConflictingBus => "declares it differently".to_owned(),
            Self::TapLanding => "where the tap ends".to_owned(),
            Self::NoModel => "also has no model".to_owned(),
            Self::SamePinOrder => "placed with the same order".to_owned(),
            Self::OpenPin => "not connected either".to_owned(),
        }
    }
}

/// Location of a DRC violation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DrcLocation {
    /// At a specific schematic coordinate
    Point { x: f64, y: f64 },
    /// On a component
    Component { id: u64, name: String },
    /// On one terminal of a placed component.
    ///
    /// A four-terminal device raises its own per-terminal findings, and a
    /// component-level location cannot say which terminal a finding is about.
    /// The point is the terminal position the extraction placed, so a reader
    /// and the canvas are sent to the pin rather than to the symbol's origin.
    Terminal {
        component_id: u64,
        /// The authored reference, which may legitimately be empty. The
        /// display falls back to the component's identity, exactly as a
        /// message does.
        component_name: String,
        pin_name: String,
        point: Point,
    },
    /// Inside an instantiated cellview, at `inner` within that cellview.
    ///
    /// `path` is the chain of instance references from the checked subject down
    /// to the cellview `inner` belongs to, which is the only thing that tells
    /// `X1/M3` from `X2/M3`. The subject's own findings are never wrapped.
    InsideInstance {
        path: InstancePath,
        view: CellViewRef,
        inner: Box<DrcLocation>,
    },
    /// On a wire
    Wire { id: u64 },
    /// On a bus.
    Bus { id: u64 },
    /// On a bus tap.
    BusTap { id: u64 },
    /// On a net label
    NetLabel { name: String },
    /// On a node: by the name the deck writes for it, and, where the drawing
    /// gives the node no name of its own, by the terminals on it.
    ///
    /// A label, a port or a global names a node, and that name is what the
    /// node is. An unnamed node's name is only the number the extractor gave
    /// it by where it is drawn, which placing anything to its left renumbers;
    /// what that node is, is the terminals on it, by component id and pin,
    /// sorted. Those are what a waiver and a finding's identity name it by.
    Node {
        net_name: String,
        /// Empty for a node the drawing names.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        terminals: Vec<(u64, String)>,
    },
    /// Global (no specific location)
    Global,
    /// A whole cellview, for a finding about the cellview itself rather than
    /// about anything drawn in it.
    CellView { reference: CellViewRef },
    /// On a symbol pin in a cell's symbol view.
    SymbolPin {
        reference: CellViewRef,
        pin_name: String,
        point: Option<Point>,
    },
}

impl DrcLocation {
    /// Get display string for this location
    pub fn display(&self) -> String {
        match self {
            Self::Point { x, y } => format!("({:.1}, {:.1})", x, y),
            Self::Component { name, .. } => format!("Component {}", name),
            Self::Terminal {
                component_id,
                component_name,
                pin_name,
                ..
            } => {
                if component_name.trim().is_empty() {
                    format!("Pin component #{component_id}.{pin_name}")
                } else {
                    format!("Pin {component_name}.{pin_name}")
                }
            }
            Self::InsideInstance { path, inner, .. } => {
                format!("{path} \u{00b7} {}", inner.display())
            }
            Self::Wire { id } => format!("Wire #{}", id),
            Self::Bus { id } => format!("Bus #{}", id),
            Self::BusTap { id } => format!("Bus tap #{}", id),
            Self::NetLabel { name } => format!("Net '{}'", name),
            Self::Node { net_name, .. } => format!("Node '{}'", net_name),
            Self::Global => "Global".to_string(),
            Self::CellView { reference } => reference.display_path(),
            Self::SymbolPin {
                reference,
                pin_name,
                ..
            } => format!("{} pin {}", reference.display_path(), pin_name),
        }
    }

    /// What the object here is called where a finding names it among others:
    /// an instance by its reference, a terminal as `R1.A`, a node or a label
    /// by its name.
    ///
    /// `within` is the occurrence the naming finding is stated at. An object
    /// inside it is named as its cellview draws it; one inside any other
    /// occurrence by the path to it, as `/X2/V1`.
    pub fn object_name(&self, within: Option<&InstancePath>) -> String {
        match self {
            Self::Component { id, name } => instance_name(*id, name),
            Self::Terminal {
                component_id,
                component_name,
                pin_name,
                ..
            } => format!(
                "{}.{pin_name}",
                instance_name(*component_id, component_name)
            ),
            Self::InsideInstance { path, inner, .. } if Some(path) == within => {
                inner.object_name(None)
            }
            Self::InsideInstance { path, inner, .. } => {
                format!("{path}/{}", inner.object_name(None))
            }
            Self::Wire { id } => format!("wire #{id}"),
            Self::Bus { id } => format!("bus #{id}"),
            Self::BusTap { id } => format!("bus tap #{id}"),
            Self::NetLabel { name } => name.trim().to_owned(),
            Self::Node { net_name, .. } => net_name.clone(),
            Self::Point { .. } | Self::Global | Self::CellView { .. } | Self::SymbolPin { .. } => {
                self.display()
            }
        }
    }
}

/// An instance's authored reference, or its identity where it has none, so a
/// name is never an empty string.
fn instance_name(id: u64, name: &str) -> String {
    if name.trim().is_empty() {
        format!("component #{id}")
    } else {
        name.to_owned()
    }
}

//=============================================================================
// DRC Result
//=============================================================================

/// Result of a DRC check.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DrcResult {
    /// All violations found
    violations: Vec<DrcViolation>,
    /// Whether the check completed successfully
    pub completed: bool,
    /// Time taken in milliseconds
    pub duration_ms: u64,
}

impl DrcResult {
    /// Create a new empty result
    pub fn new() -> Self {
        Self {
            violations: Vec::new(),
            completed: false,
            duration_ms: 0,
        }
    }

    /// Add a violation
    pub fn add_violation(&mut self, violation: DrcViolation) {
        self.violations.push(violation);
    }

    /// Get all violations, waived ones included.
    pub fn violations(&self) -> &[DrcViolation] {
        &self.violations
    }

    /// Take every violation out, leaving none.
    pub(super) fn take_violations(&mut self) -> Vec<DrcViolation> {
        std::mem::take(&mut self.violations)
    }

    /// Take the findings `taken` picks out of the result, in their order.
    pub fn take_where(&mut self, taken: impl Fn(&DrcViolation) -> bool) -> Vec<DrcViolation> {
        let (out, kept) = std::mem::take(&mut self.violations)
            .into_iter()
            .partition(taken);
        self.violations = kept;
        out
    }

    pub(super) fn violations_mut(&mut self) -> &mut [DrcViolation] {
        &mut self.violations
    }

    /// The errors (Error and Critical) that count against the design: a
    /// waived finding is listed, and is not one of them.
    pub fn errors(&self) -> Vec<&DrcViolation> {
        self.violations
            .iter()
            .filter(|v| v.counts() && v.severity >= DrcSeverity::Error)
            .collect()
    }

    /// The warnings that count against the design.
    pub fn warnings(&self) -> Vec<&DrcViolation> {
        self.violations
            .iter()
            .filter(|v| v.counts() && v.severity == DrcSeverity::Warning)
            .collect()
    }

    /// Whether any error counts against the design. A waived error does not:
    /// this is what the run gate refuses on.
    pub fn has_errors(&self) -> bool {
        self.violations
            .iter()
            .any(|v| v.counts() && v.severity >= DrcSeverity::Error)
    }

    /// Check if the design passed (no errors or critical)
    pub fn passed(&self) -> bool {
        !self.has_errors()
    }

    /// Get total violation count, waived findings included.
    pub fn total_count(&self) -> usize {
        self.violations.len()
    }
}

/// Summary of DRC results.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DrcSummary {
    pub total: usize,
    pub critical: usize,
    pub errors: usize,
    pub warnings: usize,
    pub info: usize,
    pub passed: bool,
}
