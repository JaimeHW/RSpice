//! Every design rule, once: its published code, what it is called, what it
//! checks, the severity it is reported at, how far a project may move it, and
//! whether one finding of it may be waived.
//!
//! A rule's code is what names it outside the program: on a finding the
//! Problems page lists, in a filter a reader types, as the key a stored rule
//! deck sets a severity against, and inside a waiver saved with a cellview.
//! Every one of those is written to disk or read by a person, so a code is a
//! contract, not a rendering of the variant's spelling. It is written out here
//! by hand, once per rule, and renaming a variant changes nothing a file holds.
//!
//! A rule whose finding means the deck cannot be built, or that the engine
//! will refuse it, has a floor of Error and cannot be waived: demoting or
//! waiving it would not let the run through, it would only move the failure
//! from the Problems page to the run. Every other rule but one that would
//! simulate a value nobody entered may be switched off, as Virtuoso's rule
//! setup ignores a check and KiCad's sets it to Ignore, and waived one
//! finding at a time.
//!
//! Two rules refuse the run on some findings and not others: an empty or
//! refused reference costs the deck its instance only where the netlister
//! cannot write the instance under any name. Their floor says so, rather than
//! holding every finding of the rule at the floor of the worst one: a deck
//! may switch them off, and a finding on an instance the deck cannot write is
//! still reported as an error.

use super::types::{DrcSeverity, DrcViolationType};

/// One design rule, as the program publishes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrcRule {
    /// The stable code the rule is published and stored under.
    pub code: &'static str,
    /// What the rule is called where a reader picks it out of a list.
    pub title: &'static str,
    /// What the rule checks, why it matters, and how a finding is repaired.
    pub explanation: &'static str,
    /// What a finding is reported at when the project's deck says nothing.
    ///
    /// A finding on an emitted instance the deck cannot write is reported no
    /// lower than [`DrcFloor::unwritten_instance`]; see
    /// [`DrcViolationType::severity_for_instance`].
    pub default_severity: DrcSeverity,
    /// How low the rule may be set, and how low its findings are reported.
    pub floor: DrcFloor,
    /// How high a project's deck may set the rule. Below Critical only for a
    /// rule about the project's libraries rather than the design that runs,
    /// which must never block a run.
    pub max_severity: DrcSeverity,
    /// Whether one finding of the rule may be waived.
    pub waivable: bool,
}

impl DrcRule {
    /// What a deck that sets the rule to `severity` checks it at: never
    /// below its floor and never above its ceiling.
    pub fn applied(&self, severity: DrcSeverity) -> DrcSeverity {
        severity.max(self.floor.deck).min(self.max_severity)
    }
}

/// How low a rule's findings may go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrcFloor {
    /// The lowest severity a project's deck may set the rule to.
    pub deck: DrcSeverity,
    /// The lowest severity a finding on an emitted instance the deck cannot
    /// write is reported at, whatever the deck sets. Never below
    /// [`Self::deck`]; above it only for a rule that refuses the run on such
    /// an instance and not on one the netlister still writes.
    pub unwritten_instance: DrcSeverity,
}

impl DrcFloor {
    /// One floor for every finding of the rule.
    const fn every(severity: DrcSeverity) -> Self {
        Self {
            deck: severity,
            unwritten_instance: severity,
        }
    }
}

const ENGINE_REFUSES: DrcFloor = DrcFloor::every(DrcSeverity::Error);
const ANY: DrcFloor = DrcFloor::every(DrcSeverity::Off);
/// The deck is built and runs, with a value nobody entered in place of the
/// one the finding is about: never lower than a warning.
const INVENTED_VALUE: DrcFloor = DrcFloor::every(DrcSeverity::Warning);
/// The drawing does not say which of two nets an object joins, and the deck
/// does not guess: the run waits until the author says.
const AUTHOR_MUST_DECIDE: DrcFloor = DrcFloor::every(DrcSeverity::Error);
/// Off on an instance the netlister still writes; the run is refused on one
/// it cannot write under any name.
const UNWRITTEN_REFUSES: DrcFloor = DrcFloor {
    deck: DrcSeverity::Off,
    unwritten_instance: DrcSeverity::Error,
};

impl DrcViolationType {
    /// This rule's entry. Exhaustive, so a rule cannot be added without one.
    pub const fn rule(self) -> &'static DrcRule {
        match self {
            Self::FloatingNode => &DrcRule {
                code: "DRC-FLOATING-NODE",
                title: "Floating node",
                explanation: "A net reaches only one terminal. Nothing else drives or loads it, \
                    so that terminal sits at whatever potential the rest of its device leaves it \
                    at; it is almost always a wire stopped short of the pin it was drawn toward. \
                    It never stops the solver — a dangling resistor leg follows its other end and \
                    a dangling capacitor plate is settled by the conditioning shunt — so it is a \
                    warning. Connect the net to the terminal it was meant for, or delete it.",
                default_severity: DrcSeverity::Warning,
                floor: ANY,
                max_severity: DrcSeverity::Critical,
                waivable: true,
            },
            Self::UnconnectedPin => &DrcRule {
                code: "DRC-UNCONNECTED-PIN",
                title: "Unconnected pin",
                explanation: "A terminal no conductor reaches, on a pin no interface gives a \
                    direction: a passive leg, a primitive device terminal, or a pin declared \
                    inout; or a pin of the cell itself that nothing in the cell reaches. The \
                    deck gives it a node of its own. Connect it, or mark the pin no-connect where it is meant to be left open.",
                default_severity: DrcSeverity::Warning,
                floor: ANY,
                max_severity: DrcSeverity::Critical,
                waivable: true,
            },
            Self::UndrivenInput => &DrcRule {
                code: "DRC-UNDRIVEN-INPUT",
                title: "Undriven input",
                explanation: "A pin the bound cell's interface declares an input or a supply is \
                    reached by no conductor, so nothing drives it or feeds its rail. The interface \
                    said what the pin is for, which makes this a stronger claim than an open \
                    passive leg. Connect a driver, or declare the pin bidirectional if it may be \
                    left open.",
                default_severity: DrcSeverity::Error,
                floor: ANY,
                max_severity: DrcSeverity::Critical,
                waivable: true,
            },
            Self::UnloadedOutput => &DrcRule {
                code: "DRC-UNLOADED-OUTPUT",
                title: "Unloaded output",
                explanation: "A pin the bound cell's interface declares an output drives \
                    nothing. The circuit still solves; the design just loses the signal it drew. \
                    Connect the output, or waive the finding where it is meant to be open.",
                default_severity: DrcSeverity::Warning,
                floor: ANY,
                max_severity: DrcSeverity::Critical,
                waivable: true,
            },
            Self::ConnectedNoConnect => &DrcRule {
                code: "DRC-CONNECTED-NO-CONNECT",
                title: "Connected no-connect pin",
                explanation: "A pin marked no-connect, which says it is meant to stay open, is \
                    reached by a conductor, a net label, a bus or another pin. The mark and the \
                    drawing disagree, and the deck follows the drawing. Remove the connection, \
                    or clear the mark if the pin is meant to be connected.",
                default_severity: DrcSeverity::Warning,
                floor: ANY,
                max_severity: DrcSeverity::Critical,
                waivable: true,
            },
            Self::OrphanNetLabel => &DrcRule {
                code: "DRC-ORPHAN-NET-LABEL",
                title: "Orphan net label",
                explanation: "A net label names a net no conductor carries, so the name the \
                    drawing shows reaches nothing in the deck. Attach the label to the wire it \
                    names, or remove it.",
                default_severity: DrcSeverity::Warning,
                floor: ANY,
                max_severity: DrcSeverity::Critical,
                waivable: true,
            },
            Self::DanglingWire => &DrcRule {
                code: "DRC-DANGLING-WIRE",
                title: "Dangling wire",
                explanation: "A wire segment ends on nothing: no terminal, junction, label or \
                    other wire. It adds no connection to the deck, which usually means the one \
                    it was drawn for is missing. Complete the connection or delete the segment.",
                default_severity: DrcSeverity::Warning,
                floor: ANY,
                max_severity: DrcSeverity::Critical,
                waivable: true,
            },
            Self::MalformedBus => &DrcRule {
                code: "DRC-MALFORMED-BUS",
                title: "Malformed bus",
                explanation: "A bus's geometry or its declaration cannot be read as a set of \
                    conductors. The netlister cannot expand it, so the deck is not built. Redraw \
                    the bus or correct its declaration.",
                default_severity: DrcSeverity::Error,
                floor: ENGINE_REFUSES,
                max_severity: DrcSeverity::Critical,
                waivable: false,
            },
            Self::UnnamedBus => &DrcRule {
                code: "DRC-UNNAMED-BUS",
                title: "Unnamed bus",
                explanation: "A bus carries no typed declaration, so nothing says how many \
                    conductors it holds or what they are called. The deck is built from what it \
                    touches, but a reader cannot tell what the bus means. Give it a name and a \
                    range.",
                default_severity: DrcSeverity::Warning,
                floor: ANY,
                max_severity: DrcSeverity::Critical,
                waivable: true,
            },
            Self::BusRangeConflict => &DrcRule {
                code: "DRC-BUS-RANGE-CONFLICT",
                title: "Bus range conflict",
                explanation: "Connected bus declarations, or a tap's selector, name different \
                    conductors. The netlister cannot decide which conductor is which, so the \
                    deck is not built. Make the connected declarations and the tap ranges agree.",
                default_severity: DrcSeverity::Error,
                floor: ENGINE_REFUSES,
                max_severity: DrcSeverity::Critical,
                waivable: false,
            },
            Self::DanglingBusTap => &DrcRule {
                code: "DRC-DANGLING-BUS-TAP",
                title: "Dangling bus tap",
                explanation: "Nothing meets the open end of a bus tap: a tap of one bit needs a \
                    wire there, and a tap of several bits a bus of the same range. The netlister \
                    refuses the tap, so the deck is not built. Draw the wire or bus from the \
                    end of the tap.",
                default_severity: DrcSeverity::Error,
                floor: ENGINE_REFUSES,
                max_severity: DrcSeverity::Critical,
                waivable: false,
            },
            Self::MixedBusTap => &DrcRule {
                code: "DRC-MIXED-BUS-TAP",
                title: "Mixed bus tap",
                explanation: "A bus tap joins scalar and vector connectivity in one place, so a \
                    conductor would have to be both one wire and one member of a bus. The \
                    netlister refuses it, so the deck is not built. Separate the scalar wires \
                    from the bus.",
                default_severity: DrcSeverity::Error,
                floor: ENGINE_REFUSES,
                max_severity: DrcSeverity::Critical,
                waivable: false,
            },
            Self::DuplicateBusMemberDriver => &DrcRule {
                code: "DRC-DUPLICATE-BUS-MEMBER-DRIVER",
                title: "Duplicate bus member driver",
                explanation: "More than one declared output drives the same member of a typed \
                    bus. The deck is built and runs, but the outputs fight over the conductor and \
                    its value is whichever wins. Leave one driver on the member.",
                default_severity: DrcSeverity::Error,
                floor: ANY,
                max_severity: DrcSeverity::Critical,
                waivable: true,
            },
            Self::VectorWidthMismatch => &DrcRule {
                code: "DRC-VECTOR-WIDTH-MISMATCH",
                title: "Vector width mismatch",
                explanation: "A vector port meets a bus that declares a different set of \
                    conductors, or a vector pin or instance terminal meets a bus of another \
                    width. Emitting the join would mean inventing or dropping conductors the \
                    drawing never named, so the netlister refuses it under either width policy. \
                    Declare as many bits on both ends, or tap an explicit slice of the bus.",
                default_severity: DrcSeverity::Error,
                floor: ENGINE_REFUSES,
                max_severity: DrcSeverity::Critical,
                waivable: false,
            },
            Self::OffSheetConnectorWithoutPartner => &DrcRule {
                code: "DRC-OFF-SHEET-CONNECTOR-WITHOUT-PARTNER",
                title: "Off-sheet connector without partner",
                explanation: "An off-sheet connector's name appears on only one sheet, so it \
                    connects to nothing a reader would follow it to. The net is still the net \
                    its name makes it. Place the matching connector on the other sheet, or make \
                    this an ordinary net label.",
                default_severity: DrcSeverity::Info,
                floor: ANY,
                max_severity: DrcSeverity::Critical,
                waivable: true,
            },
            Self::SupplyNamedLabel => &DrcRule {
                code: "DRC-SUPPLY-LABEL",
                title: "Label named like a supply",
                explanation: "A net label has the name of a supply on the same drawing, and its \
                    net is not the supply's. A supply symbol names a net of the whole design and \
                    a label names one of its own drawing, so the two are separate nets although \
                    they read alike. Make the label a supply symbol to connect it, or give its \
                    net another name.",
                default_severity: DrcSeverity::Warning,
                floor: ANY,
                max_severity: DrcSeverity::Critical,
                waivable: true,
            },
            Self::AmbiguousCrossing => &DrcRule {
                code: "DRC-AMBIGUOUS-CROSSING",
                title: "Ambiguous crossing",
                explanation: "A net label, pin or bus-tap end sits exactly where two wires cross \
                    with no junction. Two wires crossing without a junction are two nets, so the \
                    object does not say which one it joins, and it is joined to neither rather \
                    than to a guess. The run waits until the drawing says: place a junction to \
                    join the wires, or move the object onto one of them.",
                default_severity: DrcSeverity::Error,
                floor: AUTHOR_MUST_DECIDE,
                max_severity: DrcSeverity::Critical,
                waivable: false,
            },
            Self::ShortedOutputs => &DrcRule {
                code: "DRC-SHORTED-OUTPUTS",
                title: "Shorted outputs",
                explanation: "Two or more logic outputs share one net: pins of digital modules, \
                    or pins whose discipline is logic. The deck is built and runs, but the \
                    outputs drive against each other. Leave one logic output on the net. Analog \
                    outputs on one net, as current outputs summing into a load are, are not \
                    this finding.",
                default_severity: DrcSeverity::Error,
                floor: ANY,
                max_severity: DrcSeverity::Critical,
                waivable: true,
            },
            Self::MissingGround => &DrcRule {
                code: "DRC-MISSING-GROUND",
                title: "Missing ground",
                explanation: "Analog and mixed designs need a reference node. Add a ground \
                    symbol anywhere in the connected hierarchy. For a purely digital design, \
                    compile each HDL module to confirm that it uses only logic.",
                default_severity: DrcSeverity::Critical,
                floor: ENGINE_REFUSES,
                max_severity: DrcSeverity::Critical,
                waivable: false,
            },
            Self::SourceToSource => &DrcRule {
                code: "DRC-SOURCE-TO-SOURCE",
                title: "Source to source",
                explanation: "Independent voltage sources close a loop among themselves, which \
                    leaves the loop's current undetermined: the matrix is singular and the \
                    engine refuses the run. Put a series element in the loop, or remove one of \
                    its sources.",
                default_severity: DrcSeverity::Error,
                floor: ENGINE_REFUSES,
                max_severity: DrcSeverity::Critical,
                waivable: false,
            },
            Self::ShortedPart => &DrcRule {
                code: "DRC-SHORTED-PART",
                title: "Shorted part",
                explanation: "One wire runs on through both pins of a two-terminal part, so both \
                    ends of the part are one node. The deck is built and runs, but the part does \
                    nothing in it. Break the wire between the pins, or move the part off it.",
                default_severity: DrcSeverity::Warning,
                floor: ANY,
                max_severity: DrcSeverity::Critical,
                waivable: true,
            },
            Self::TiedInterfacePin => &DrcRule {
                code: "DRC-TIED-INTERFACE-PIN",
                title: "Interface pin tied inside its cell",
                explanation: "An interface pin of the cell is wired to another of its pins, or to \
                    ground, inside the cell. One net of a cell is one node of its definition, so \
                    a placed copy could connect only one of the pins and the other would be open. \
                    A cell drawn this way cannot be placed in a run. Separate the two, or remove \
                    one pin.",
                default_severity: DrcSeverity::Error,
                floor: ENGINE_REFUSES,
                max_severity: DrcSeverity::Critical,
                waivable: false,
            },
            Self::UndrivenNet => &DrcRule {
                code: "DRC-UNDRIVEN-NET",
                title: "Undriven net",
                explanation: "Two or more pins their interfaces declare inputs share a net, and \
                    nothing on it drives them: no declared output, no source, no passive or \
                    bidirectional terminal, no port and no global. The inputs read a node no \
                    element sets. Connect a driver to the net, or declare one of its pins an \
                    output.",
                default_severity: DrcSeverity::Error,
                floor: ANY,
                max_severity: DrcSeverity::Critical,
                waivable: true,
            },
            Self::SplitGlobalNet => &DrcRule {
                code: "DRC-SPLIT-GLOBAL-NET",
                title: "Global net in two parts",
                explanation: "A global net is wired to ground, or to a pin of the cell, in one \
                    cellview, while the rest of the design uses the global apart from that net. \
                    The deck writes one name for a net, so the two would be separate nodes \
                    although the drawing connects them, and the deck is not built. Take the \
                    connection away, or use one name for both nets.",
                default_severity: DrcSeverity::Error,
                floor: ENGINE_REFUSES,
                max_severity: DrcSeverity::Critical,
                waivable: false,
            },
            Self::SupplyWithoutSource => &DrcRule {
                code: "DRC-SUPPLY-WITHOUT-SOURCE",
                title: "Supply without a source",
                explanation: "A supply symbol names a net and gives it no voltage. Nothing in the \
                    design sets the voltage of this one: no source stands on it, and none reaches \
                    it through other parts. The run solves the net at 0 V, or at what the rest of \
                    the circuit leaves on it. Place a voltage source on the supply.",
                default_severity: DrcSeverity::Warning,
                floor: ANY,
                max_severity: DrcSeverity::Critical,
                waivable: true,
            },
            Self::RecursiveInstantiation => &DrcRule {
                code: "DRC-RECURSIVE-INSTANTIATION",
                title: "Recursive instantiation",
                explanation: "A cellview reaches itself through its own instances, directly or \
                    through other cellviews. The design has no finite expansion, so there is no \
                    deck to run and nothing below the repeated occurrence is checked. Remove the \
                    instance that reaches its own cellview, or bind it to another view.",
                default_severity: DrcSeverity::Critical,
                floor: ENGINE_REFUSES,
                max_severity: DrcSeverity::Critical,
                waivable: false,
            },
            Self::UnusedCellView => &DrcRule {
                code: "DRC-UNUSED-CELLVIEW",
                title: "Unused cellview",
                explanation: "A schematic in one of the project's own libraries that the design, \
                    walked from the simulation root under its configuration, never reaches. \
                    Nothing in it is simulated or checked with the design, so an edit to it \
                    changes nothing a run reports. Reference and technology libraries are never \
                    reported. Only Check Design reports it, because only a walk of the whole \
                    design knows what it reached. It says something about the project's \
                    libraries rather than about an object in a drawing, so it is a note, is \
                    never set above a warning and never blocks a run, and is not waived: \
                    instantiate the cellview, delete it, or move it to a reference library.",
                default_severity: DrcSeverity::Info,
                floor: ANY,
                max_severity: DrcSeverity::Warning,
                waivable: false,
            },
            Self::DuplicateName => &DrcRule {
                code: "DRC-DUPLICATE-NAME",
                title: "Duplicate name",
                explanation: "Two cards the deck writes carry one name. The engine rejects a \
                    duplicate element name, so the run is refused. Rename one of the components.",
                default_severity: DrcSeverity::Critical,
                floor: ENGINE_REFUSES,
                max_severity: DrcSeverity::Critical,
                waivable: false,
            },
            Self::EmptyName => &DrcRule {
                code: "DRC-EMPTY-NAME",
                title: "Empty name",
                explanation: "An emitted instance has no reference designator. Where the \
                    netlister writes it under a name it chose, the run starts and its results \
                    carry that name, so it is a warning a deck may lower. Where the deck cannot \
                    carry the instance at all, the run is refused, and the finding is an error \
                    whatever the deck sets. An object that writes no card is not checked. Assign \
                    a reference designator.",
                default_severity: DrcSeverity::Warning,
                floor: UNWRITTEN_REFUSES,
                max_severity: DrcSeverity::Critical,
                waivable: false,
            },
            Self::InvalidName => &DrcRule {
                code: "DRC-INVALID-NAME",
                title: "Invalid name",
                explanation: "An emitted instance's reference designator is one the deck cannot \
                    carry as written. Where the netlister writes the instance under a name it \
                    chose, it is a warning a deck may lower; where the instance cannot be written \
                    at all, the run is refused and the finding is an error whatever the deck \
                    sets. So it is for a net label or a pin of the cell with a name the deck \
                    cannot carry, or a pin with none. An object that writes no card is not \
                    checked. Use letters, digits and underscores.",
                default_severity: DrcSeverity::Warning,
                floor: UNWRITTEN_REFUSES,
                max_severity: DrcSeverity::Critical,
                waivable: false,
            },
            Self::JoinedNetNames => &DrcRule {
                code: "DRC-JOINED-NET-NAMES",
                title: "Two names on one net",
                explanation: "Two different names are written on one net: two rails are wired \
                    together, or a ground symbol stands on a net that has a name. Every net \
                    with either name is one node in the deck, which goes by one of them. Take \
                    the connection away where the nets are meant to be apart, remove one of the \
                    names where they are not, or waive the finding.",
                default_severity: DrcSeverity::Warning,
                floor: ANY,
                max_severity: DrcSeverity::Critical,
                waivable: true,
            },
            Self::CaseCollidingNetNames => &DrcRule {
                code: "DRC-CASE-COLLIDING-NET-NAMES",
                title: "Case-colliding net names",
                explanation: "Two authored net names differ only by case. The deck is \
                    case-insensitive and folds them into one node, so the drawing shows two nets \
                    the simulation has as one. Spell both names the same way, or rename one of \
                    the two nets.",
                default_severity: DrcSeverity::Error,
                floor: ANY,
                max_severity: DrcSeverity::Critical,
                waivable: true,
            },
            Self::MissingParameter => &DrcRule {
                code: "DRC-MISSING-PARAMETER",
                title: "Missing parameter",
                explanation: "A component leaves a required parameter empty. The netlister still \
                    writes the card, with a value nobody entered in its place, so the run \
                    simulates a circuit that is not the drawing. A deck may lower it to a \
                    warning and no further, and a finding cannot be waived. Set the parameter.",
                default_severity: DrcSeverity::Error,
                floor: INVENTED_VALUE,
                max_severity: DrcSeverity::Critical,
                waivable: false,
            },
            Self::ValueOutOfRange => &DrcRule {
                code: "DRC-VALUE-OUT-OF-RANGE",
                title: "Value out of range",
                explanation: "A parameter's value lies outside the range its schema declares. \
                    The deck is built and runs with it. Check the value; waive the finding where \
                    the out-of-range value is deliberate.",
                default_severity: DrcSeverity::Warning,
                floor: ANY,
                max_severity: DrcSeverity::Critical,
                waivable: true,
            },
            Self::RefusedSetting => &DrcRule {
                code: "DRC-REFUSED-SETTING",
                title: "Refused setting",
                explanation: "A part's setting is one the part cannot run with, such as an \
                    electronic load's resistance, knee voltage or current limit at or below \
                    zero, or an S-parameter block without a Touchstone file. The netlister writes no card for the part, so the run is refused. \
                    The property sheet says the same under the field. Correct the setting.",
                default_severity: DrcSeverity::Error,
                floor: ENGINE_REFUSES,
                max_severity: DrcSeverity::Critical,
                waivable: false,
            },
            Self::RefusedDirective => &DrcRule {
                code: "DRC-REFUSED-DIRECTIVE",
                title: "Refused directive line",
                explanation: "A SPICE directive note has a line the netlist cannot take from a \
                    drawing: an analysis or a sweep, which the test owns, an .end, or a + line \
                    with no line above it. The run is refused while it is there. Correct the \
                    line, or delete it.",
                default_severity: DrcSeverity::Error,
                floor: ENGINE_REFUSES,
                max_severity: DrcSeverity::Critical,
                waivable: false,
            },
            Self::UnknownComponent => &DrcRule {
                code: "DRC-UNKNOWN-COMPONENT",
                title: "Unknown component",
                explanation: "An emitted cell instance's master resolves to nothing the \
                    netlister can write, so the deck cannot carry the instance and the run is \
                    refused. It is only asked where the hierarchy can answer, and an object that \
                    writes no card is not checked. Check the component type, or define its \
                    model.",
                default_severity: DrcSeverity::Error,
                floor: ENGINE_REFUSES,
                max_severity: DrcSeverity::Critical,
                waivable: false,
            },
            Self::UnresolvedReference => &DrcRule {
                code: "DRC-UNRESOLVED-REFERENCE",
                title: "Unresolved reference",
                explanation: "An instance names another instance — a current-controlled source \
                    its controlling element — by a reference that names no single instance of \
                    its cellview. The deck writes it as an element the engine does not have, \
                    and the run fails at parse. Name exactly one instance.",
                default_severity: DrcSeverity::Error,
                floor: ENGINE_REFUSES,
                max_severity: DrcSeverity::Critical,
                waivable: false,
            },
            Self::MissingModel => &DrcRule {
                code: "DRC-MISSING-MODEL",
                title: "Missing model",
                explanation: "A part names no model, and the standard SPICE defaults would \
                    misdescribe it: a zener diode would have no breakdown voltage, a Schottky \
                    diode or an LED a silicon junction, a tunnel diode no negative resistance, \
                    and a self-heating transistor a thermal terminal that joins nothing. The \
                    deck cannot carry the part, so the run is refused. Each kind of part is one \
                    finding, however many parts it counts, since each kind needs a model of its \
                    own.",
                default_severity: DrcSeverity::Error,
                floor: ENGINE_REFUSES,
                max_severity: DrcSeverity::Critical,
                waivable: false,
            },
            Self::PinOrderChanged => &DrcRule {
                code: "DRC-PART-PIN-ORDER",
                title: "Pin order changed",
                explanation: "A part placed from a model file connects its pins in the order its \
                    subcircuit took them when it was placed, and the subcircuit a run reads now \
                    takes them in another: the test reads another section of the file, or the \
                    file changed. The deck writes the pins in the placed order, so the run joins \
                    them to other nets than the drawing shows. Place the part again, or read a \
                    section that takes the pins in the same order. Each subcircuit and order is \
                    one finding, however many parts it counts.",
                default_severity: DrcSeverity::Warning,
                floor: ANY,
                max_severity: DrcSeverity::Critical,
                waivable: true,
            },
            Self::SymbolUnplacedPin => &DrcRule {
                code: "SYMBOL-UNPLACED-PIN",
                title: "Unplaced symbol pin",
                explanation: "A pin the cell's interface requires has no terminal on the symbol. \
                    Every instance placed from the symbol then draws fewer terminals than the \
                    interface declares, and the netlister refuses it. A warning while the \
                    symbol and its schematic are still being drawn, in either order. Place the \
                    pin on the terminal grid.",
                default_severity: DrcSeverity::Warning,
                floor: ANY,
                max_severity: DrcSeverity::Critical,
                waivable: false,
            },
            Self::SymbolOrphanedPin => &DrcRule {
                code: "SYMBOL-ORPHANED-PIN",
                title: "Orphaned symbol pin",
                explanation: "The symbol carries a pin its interface does not declare: the \
                    cell's schematic, its compiled Verilog-A module, or the model the symbol is \
                    bound to. Every instance placed from it draws more terminals than the \
                    interface declares, and the netlister refuses it. A warning while the symbol \
                    and its interface are still being drawn, in either order. Click the finding \
                    to select the pin and press Delete, or declare the port where the interface \
                    is read from.",
                default_severity: DrcSeverity::Warning,
                floor: ANY,
                max_severity: DrcSeverity::Critical,
                waivable: false,
            },
            Self::SymbolPinOffGrid => &DrcRule {
                code: "SYMBOL-PIN-OFF-GRID",
                title: "Symbol pin off grid",
                explanation: "A symbol pin's terminal is off the terminal grid, so a wire drawn \
                    on the grid cannot end on it and the pin is left open wherever the symbol \
                    is placed. Move the pin onto the grid.",
                default_severity: DrcSeverity::Error,
                floor: ANY,
                max_severity: DrcSeverity::Critical,
                waivable: true,
            },
            Self::SymbolOverlappingPin => &DrcRule {
                code: "SYMBOL-OVERLAPPING-PIN",
                title: "Overlapping symbol pins",
                explanation: "Two of the symbol's pins have their terminals at one point, so a \
                    wire drawn to it joins both, and every instance placed from the symbol ties \
                    their two nets together. Click the finding to select the pin and press \
                    Delete, or drag it off the other pin.",
                default_severity: DrcSeverity::Warning,
                floor: ANY,
                max_severity: DrcSeverity::Critical,
                waivable: false,
            },
            Self::SymbolModelFamily => &DrcRule {
                code: "SYMBOL-MODEL-FAMILY",
                title: "Symbol bound to another cell",
                explanation: "The symbol is bound to the model of a different cell, so its \
                    instances netlist as that cell's model. Bind the symbol to this cell's \
                    model, or move it to the cell it belongs to.",
                default_severity: DrcSeverity::Warning,
                floor: ANY,
                max_severity: DrcSeverity::Critical,
                waivable: false,
            },
        }
    }

    /// The stable code this rule is published under.
    ///
    /// A schematic rule is in the `DRC-` family; a symbol's pin contract is not
    /// one of a schematic's electrical rules, and its three codes say so.
    pub const fn rule_code(self) -> &'static str {
        self.rule().code
    }

    /// The rule `code` names, or `None` where this build has no such rule.
    pub fn from_rule_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|rule| rule.rule_code() == code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The code each rule is published under, written out a second time.
    ///
    /// The table above is what the program reads; this is what files already
    /// hold. Exhaustive, so a new rule does not compile until it is given a
    /// code here too, and an edit to a code in the table fails here rather
    /// than silently orphaning every deck row and waiver written under it.
    fn published_code(rule: DrcViolationType) -> &'static str {
        match rule {
            DrcViolationType::FloatingNode => "DRC-FLOATING-NODE",
            DrcViolationType::UnconnectedPin => "DRC-UNCONNECTED-PIN",
            DrcViolationType::UndrivenInput => "DRC-UNDRIVEN-INPUT",
            DrcViolationType::UnloadedOutput => "DRC-UNLOADED-OUTPUT",
            DrcViolationType::ConnectedNoConnect => "DRC-CONNECTED-NO-CONNECT",
            DrcViolationType::OrphanNetLabel => "DRC-ORPHAN-NET-LABEL",
            DrcViolationType::DanglingWire => "DRC-DANGLING-WIRE",
            DrcViolationType::MalformedBus => "DRC-MALFORMED-BUS",
            DrcViolationType::UnnamedBus => "DRC-UNNAMED-BUS",
            DrcViolationType::BusRangeConflict => "DRC-BUS-RANGE-CONFLICT",
            DrcViolationType::DanglingBusTap => "DRC-DANGLING-BUS-TAP",
            DrcViolationType::MixedBusTap => "DRC-MIXED-BUS-TAP",
            DrcViolationType::DuplicateBusMemberDriver => "DRC-DUPLICATE-BUS-MEMBER-DRIVER",
            DrcViolationType::VectorWidthMismatch => "DRC-VECTOR-WIDTH-MISMATCH",
            DrcViolationType::OffSheetConnectorWithoutPartner => {
                "DRC-OFF-SHEET-CONNECTOR-WITHOUT-PARTNER"
            }
            DrcViolationType::AmbiguousCrossing => "DRC-AMBIGUOUS-CROSSING",
            DrcViolationType::SupplyNamedLabel => "DRC-SUPPLY-LABEL",
            DrcViolationType::ShortedOutputs => "DRC-SHORTED-OUTPUTS",
            DrcViolationType::MissingGround => "DRC-MISSING-GROUND",
            DrcViolationType::SourceToSource => "DRC-SOURCE-TO-SOURCE",
            DrcViolationType::ShortedPart => "DRC-SHORTED-PART",
            DrcViolationType::TiedInterfacePin => "DRC-TIED-INTERFACE-PIN",
            DrcViolationType::UndrivenNet => "DRC-UNDRIVEN-NET",
            DrcViolationType::SplitGlobalNet => "DRC-SPLIT-GLOBAL-NET",
            DrcViolationType::SupplyWithoutSource => "DRC-SUPPLY-WITHOUT-SOURCE",
            DrcViolationType::RecursiveInstantiation => "DRC-RECURSIVE-INSTANTIATION",
            DrcViolationType::UnusedCellView => "DRC-UNUSED-CELLVIEW",
            DrcViolationType::DuplicateName => "DRC-DUPLICATE-NAME",
            DrcViolationType::EmptyName => "DRC-EMPTY-NAME",
            DrcViolationType::InvalidName => "DRC-INVALID-NAME",
            DrcViolationType::JoinedNetNames => "DRC-JOINED-NET-NAMES",
            DrcViolationType::CaseCollidingNetNames => "DRC-CASE-COLLIDING-NET-NAMES",
            DrcViolationType::MissingParameter => "DRC-MISSING-PARAMETER",
            DrcViolationType::ValueOutOfRange => "DRC-VALUE-OUT-OF-RANGE",
            DrcViolationType::RefusedSetting => "DRC-REFUSED-SETTING",
            DrcViolationType::RefusedDirective => "DRC-REFUSED-DIRECTIVE",
            DrcViolationType::UnknownComponent => "DRC-UNKNOWN-COMPONENT",
            DrcViolationType::UnresolvedReference => "DRC-UNRESOLVED-REFERENCE",
            DrcViolationType::MissingModel => "DRC-MISSING-MODEL",
            DrcViolationType::PinOrderChanged => "DRC-PART-PIN-ORDER",
            DrcViolationType::SymbolUnplacedPin => "SYMBOL-UNPLACED-PIN",
            DrcViolationType::SymbolOrphanedPin => "SYMBOL-ORPHANED-PIN",
            DrcViolationType::SymbolPinOffGrid => "SYMBOL-PIN-OFF-GRID",
            DrcViolationType::SymbolOverlappingPin => "SYMBOL-OVERLAPPING-PIN",
            DrcViolationType::SymbolModelFamily => "SYMBOL-MODEL-FAMILY",
        }
    }

    #[test]
    fn every_rule_keeps_the_code_files_were_written_under() {
        for rule in DrcViolationType::ALL {
            assert_eq!(rule.rule_code(), published_code(rule), "{rule:?}");
        }
    }

    #[test]
    fn every_code_is_distinct_and_names_its_rule_back() {
        let mut codes = std::collections::BTreeSet::new();
        for rule in DrcViolationType::ALL {
            let code = rule.rule_code();
            assert!(codes.insert(code), "two rules share the code {code}");
            assert_eq!(DrcViolationType::from_rule_code(code), Some(rule));
        }
        assert_eq!(DrcViolationType::from_rule_code("DRC-NOT-A-RULE"), None);
        // A code is matched exactly: a reader's spelling is not an identity.
        assert_eq!(DrcViolationType::from_rule_code("drc-floating-node"), None);
    }

    /// `ALL` lists every variant the enum has.
    ///
    /// A fixed-length array does not prove that: a variant added to the enum
    /// and not to the array compiles, and the merge that brought in
    /// `UnresolvedReference` did exactly that. Serde's derive does know every
    /// variant, and names them all when it refuses one it does not know.
    #[test]
    fn the_rule_listing_names_every_variant() {
        let error = serde_json::from_str::<DrcViolationType>("\"NotARule\"")
            .expect_err("an unknown variant is refused")
            .to_string();
        let (_, expected) = error
            .split_once("expected one of ")
            .expect("serde names the variants it expected");
        let declared = expected
            .split(", ")
            .map(|name| name.trim_matches(|c: char| c == '`' || c.is_whitespace()))
            .map(|name| name.split('`').next().unwrap_or(name))
            .collect::<Vec<_>>();
        let listed = DrcViolationType::ALL
            .iter()
            .map(|rule| format!("{rule:?}"))
            .collect::<Vec<_>>();
        assert_eq!(declared, listed);
    }

    /// Every rule says what it is, no rule's default is below what the
    /// project may set it to, and no floor for an unwritten instance is below
    /// the rule's own.
    #[test]
    fn every_entry_is_complete_and_consistent() {
        for rule in DrcViolationType::ALL {
            let entry = rule.rule();
            assert!(!entry.title.is_empty(), "{rule:?}");
            assert!(entry.explanation.len() > 80, "{rule:?}");
            assert!(!entry.explanation.contains("  "), "{rule:?}");
            assert!(!rule.suggested_fix().is_empty(), "{rule:?}");
            assert!(entry.default_severity >= entry.floor.deck, "{rule:?}");
            assert!(entry.default_severity <= entry.max_severity, "{rule:?}");
            assert!(
                entry.floor.unwritten_instance >= entry.floor.deck,
                "{rule:?}"
            );
            assert!(
                entry.floor.unwritten_instance <= entry.max_severity,
                "{rule:?}"
            );
        }
    }

    /// Whether a cellview is used says something about the project's
    /// libraries, not about the design that runs, so no deck may make it
    /// block a run. It is the one rule held below Critical.
    #[test]
    fn only_an_unused_cellview_is_held_below_an_error() {
        for rule in DrcViolationType::ALL {
            let ceiling = rule.rule().max_severity;
            if rule == DrcViolationType::UnusedCellView {
                assert_eq!(ceiling, DrcSeverity::Warning);
            } else {
                assert_eq!(ceiling, DrcSeverity::Critical, "{rule:?}");
            }
        }
    }

    /// A rule some finding of which refuses the run whatever the deck sets
    /// may not be waived: a waiver would not let the run through, it would
    /// only move the failure from the Problems page to the run. Every
    /// waivable rule may also be set as low as a note. `MissingParameter` is
    /// the one rule that is neither demotable to a note nor waivable, because
    /// the deck it builds is not the drawing.
    #[test]
    fn a_rule_that_refuses_the_run_can_neither_be_demoted_nor_waived() {
        for rule in DrcViolationType::ALL {
            let entry = rule.rule();
            if entry.floor.unwritten_instance >= DrcSeverity::Error {
                assert!(!entry.waivable, "{rule:?}");
            }
            if entry.waivable {
                assert_eq!(entry.floor, ANY, "{rule:?}");
            }
        }
        for rule in [
            DrcViolationType::DuplicateName,
            DrcViolationType::UnresolvedReference,
            DrcViolationType::UnknownComponent,
            DrcViolationType::RecursiveInstantiation,
            DrcViolationType::MissingGround,
            DrcViolationType::SourceToSource,
            DrcViolationType::VectorWidthMismatch,
            DrcViolationType::MissingModel,
        ] {
            assert_eq!(rule.rule().floor, ENGINE_REFUSES, "{rule:?}");
        }
        assert_eq!(
            DrcViolationType::MissingParameter.rule().floor.deck,
            DrcSeverity::Warning
        );
    }

    /// An empty or refused reference refuses the run only where the instance
    /// cannot be written. The deck may lower what the netlister writes under a
    /// name it chose, and nothing else.
    #[test]
    fn a_reference_finding_is_held_at_an_error_only_on_an_unwritten_instance() {
        for rule in [DrcViolationType::EmptyName, DrcViolationType::InvalidName] {
            assert_eq!(rule.rule().floor, UNWRITTEN_REFUSES, "{rule:?}");
            assert_eq!(rule.floor_for_instance(true), DrcSeverity::Off);
            assert_eq!(rule.floor_for_instance(false), DrcSeverity::Error);
            assert_eq!(rule.severity_for_instance(true), DrcSeverity::Warning);
            assert_eq!(rule.severity_for_instance(false), DrcSeverity::Error);
        }
        // A master that resolves to nothing is never written.
        let unknown = DrcViolationType::UnknownComponent;
        assert_eq!(unknown.severity_for_instance(false), DrcSeverity::Error);
        assert_eq!(unknown.floor_for_instance(false), DrcSeverity::Error);
    }
}
