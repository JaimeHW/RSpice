//! What the rules examine.
//!
//! Every fact here is read off the design's one connectivity extraction. The
//! rules never see wires, junctions, or label positions, because judging those
//! again would be a second extraction and two extractions disagree.

use crate::schematic::component::{ModelRequirement, WrittenCard};
use crate::schematic::port::PortDirection;
use rspice_design_model::Point;

/// Simplified component info for DRC checking.
#[derive(Debug, Clone)]
pub struct ComponentInfo {
    pub id: u64,
    /// Authored reference designator. Structural objects may legitimately
    /// leave this empty; emitted instances may not.
    pub name: String,
    /// What kind of part it is, as the palette names it.
    pub component_type: String,
    pub pins: Vec<PinInfo>,
    pub is_voltage_source: bool,
    /// A voltage source the deck writes behind a series resistance, its `rs`,
    /// read through [`crate::schematic::component::Component::source_parasitics`]
    /// as the netlister reads it. The source then drives a node of its own,
    /// which only that resistor joins to the drawn `+` net, so it is not an
    /// ideal branch between the drawn nets and closes no loop of sources.
    pub series_resistance: bool,
    /// A drawn ground symbol. Its own terminal is what binds node 0, so it is
    /// not evidence that the circuit reaches ground.
    pub is_ground_symbol: bool,
    /// Whether this component emits a SPICE instance and therefore owns a
    /// required reference designator.
    pub reference_required: bool,
    /// Exact schema validation failure for a non-empty authored reference.
    /// Extraction computes this with the component's effective primitive or
    /// model-bound prefix; the checker never guesses from display text.
    pub reference_error: Option<String>,
    /// The cards the deck writes because this instance is drawn, under the
    /// names it writes them, or `None` when the netlister cannot write the
    /// instance at all.
    ///
    /// Most instances write one card, their own element. Some make the deck
    /// write others beside it, as a current-controlled source with no
    /// controlling element of its own writes its sense source, or in its
    /// place, as a transformer is written as its windings and their coupling.
    /// A coupling is written once per winding set, so it is listed under one
    /// instance only, and a drawn coupling the deck does not write lists none.
    ///
    /// The names differ from the reference where the schema refuses it: the
    /// netlister names an unnamed primitive `<prefix><id>` and prefixes one
    /// that starts with the wrong letter, so the run still starts, under a
    /// name the results will carry. A cell instance is addressed by its
    /// occurrence path as well, so one whose reference is not a path segment
    /// cannot be written.
    pub written_cards: Option<Vec<WrittenCard>>,
    /// A placed interface port. Its terminal is where the cellview's node
    /// continues into the parent, which is a connection no terminal inside
    /// the cellview represents.
    pub is_interface_port: bool,
    /// Exact type-resolution status. `None` means the extraction boundary did
    /// not have enough hierarchy authority to decide; fail-open is mandatory
    /// in that case so flat compatibility callers do not invent unknown
    /// project-cell findings.
    pub component_known: Option<bool>,
    /// Required effective properties that the canonical component schema
    /// proves are absent. Defaults accepted by the property editor are
    /// effective values and therefore never appear here.
    pub missing_parameters: Vec<String>,
    /// Definite numeric constants outside explicit canonical schema bounds.
    /// Symbolic expressions and values without a registered range are omitted.
    pub out_of_range_parameters: Vec<ParameterRangeIssue>,
    /// What the part's own setting contract says about its fields, as its
    /// property sheet shows it under each field: an electronic load's
    /// resistance at zero is refused, a negative current is warned of; an
    /// S-parameter block without a file is refused.
    pub setting_findings: Vec<SettingFinding>,
    /// References this instance makes to another instance by name that do
    /// not name exactly one instance of its cellview, so the deck cannot
    /// write them as an element the engine has.
    pub broken_references: Vec<BrokenReference>,
    /// What the part is, where it names no model and the standard SPICE
    /// defaults would misdescribe it, so the deck cannot carry it until a
    /// model is chosen. Read through
    /// [`crate::schematic::component::Component::unchosen_model`], the
    /// question the netlister asks.
    pub model_required: Option<ModelRequirement>,
    /// The nodes this instance's expression reads by name, as a behavioral
    /// source's `v(b7)` does: the deck spelling of each, once.
    pub expression_reads: Vec<String>,
}

/// One reference an instance makes to another by name — a current-controlled
/// source's controlling element — that names no single instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokenReference {
    /// The parameter that carries the reference.
    pub parameter: String,
    /// The reference as authored.
    pub reference: String,
    /// More than one instance answers to it, rather than none.
    pub ambiguous: bool,
    /// The other instances that answer to it, by id and authored reference,
    /// where more than one does.
    pub candidates: Vec<(u64, String)>,
}

/// One exact parameter-range failure extracted from the canonical property
/// schema. Keeping the structured values avoids parsing human error text in
/// the checker and makes messages deterministic.
#[derive(Debug, Clone, PartialEq)]
pub struct ParameterRangeIssue {
    pub name: String,
    pub display_name: String,
    pub value: f64,
    pub min: Option<f64>,
    pub max: Option<f64>,
}

/// One sentence a part's setting contract states about one of its fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingFinding {
    /// The field it is about.
    pub field: String,
    /// The sentence, as the property sheet shows it under the field.
    pub message: String,
    /// The netlister writes no card for the part while it stands.
    pub refused: bool,
}

/// Simplified pin info.
#[derive(Debug, Clone)]
pub struct PinInfo {
    pub name: String,
    /// The node name the deck writes for this terminal. It comes from the one
    /// extraction, so a rule that quotes it quotes what the engine will see.
    pub net_name: String,
    /// What a declaration says this terminal is, where anything declares it.
    ///
    /// `None` is the primitive case, and it is the honest answer rather than a
    /// missing one: a resistor leg, a capacitor plate and a MOSFET terminal
    /// have no interface to read a direction off, so nothing may conclude that
    /// such a terminal is an input. `InOut` is the interface's own
    /// "bidirectional or unclassified" and claims no more than `None` does.
    pub direction: Option<PortDirection>,
    /// The terminal carries a logic signal: a digital module's port, or a
    /// terminal whose discipline is logic. Only such an output forces its
    /// node to a level another output can fight; two analog outputs on one
    /// node, as current outputs summing into a load are, is a circuit.
    pub logic: bool,
    /// Terminal position in schematic space.
    pub point: Point,
    /// Whether anything else in the drawing meets this terminal. Decided by
    /// the extraction, which is the only thing that knows the geometry.
    pub attached: bool,
    /// The terminal may be left open: the netlister writes `null` for it
    /// when nothing meets it, as it does for the set and reset inputs of the
    /// built-in XSPICE flip-flops and latches, or the author marked it
    /// no-connect and nothing meets it.
    pub optional: bool,
    /// The author marked this terminal no-connect: it is meant to stay open.
    pub no_connect: bool,
    /// The node this terminal stands on is a global the deck declares, so it
    /// continues into every other cellview that names it.
    pub on_global: bool,
    /// The terminal is a MOSFET's bulk or substrate, which an open-pin
    /// finding tells the author where to tie.
    pub bulk: bool,
}

impl PinInfo {
    /// Whether this terminal drives the node it stands on as a logic
    /// output, the one kind of driver a second driver on the node fights.
    ///
    /// Only a declared logic output does. A terminal nothing classified is
    /// not a driver and is not a load either — it is simply unclassified,
    /// which is why no rule may read the absence of a declaration as a
    /// direction. An analog output is declared, but two of them on one node
    /// are what a current-summing stage is, as Spectre and Virtuoso's
    /// checks take them.
    pub fn drives(&self) -> bool {
        self.logic && self.direction == Some(PortDirection::Out)
    }
}
