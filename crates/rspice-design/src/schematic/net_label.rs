//! Net Labels and Junctions
//!
//! Types for naming nets and handling wire junctions.

use rspice_core_base::naming::is_node_name_character;
use rspice_core_netlist::netlist::{SourceKind, comment_start};
use rspice_design_model::Point;
use rspice_design_model::design_management::CrossSheetPortDirection;
use serde::{Deserialize, Serialize};

use super::label_layout::TextEdge;
use super::rotation::Rotation;

// =============================================================================
// Net Label
// =============================================================================

/// What a net label claims about where its name lives.
///
/// Netlisting joins labels by name and nothing else, so the kind never changes
/// connectivity. It records the author's declaration that a name is expected to
/// reappear on another sheet of the same cellview, which is what lets the canvas
/// draw a connector and lets checks demand a partner.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum NetLabelKind {
    /// A name assigned on the sheet that carries it.
    #[default]
    Local,

    /// A name declared to continue on another sheet of the same cellview.
    OffSheet { direction: CrossSheetPortDirection },

    /// A supply rail. Placing one declares its name global: it joins every
    /// sheet and every cell of the design, and the deck writes `.GLOBAL`.
    /// The symbol turns as any symbol does, `rotation` clockwise from the
    /// way its glyph stands.
    Supply {
        glyph: SupplyGlyph,
        #[serde(default, skip_serializing_if = "is_upright")]
        rotation: Rotation,
    },
}

fn is_upright(rotation: &Rotation) -> bool {
    *rotation == Rotation::R0
}

/// The way a supply symbol's stem points from its pin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupplyDirection {
    Up,
    Right,
    Down,
    Left,
}

impl SupplyDirection {
    /// Clockwise from up.
    pub const ALL: [Self; 4] = [Self::Up, Self::Right, Self::Down, Self::Left];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Up => "Up",
            Self::Right => "Right",
            Self::Down => "Down",
            Self::Left => "Left",
        }
    }

    /// Quarter turns clockwise from up to the way `glyph` stands upright.
    const fn upright(glyph: SupplyGlyph) -> usize {
        match glyph {
            SupplyGlyph::Bar | SupplyGlyph::Arrow => 0,
            SupplyGlyph::Down => 2,
        }
    }

    /// The way `glyph` points once turned clockwise by `rotation`.
    pub fn of(glyph: SupplyGlyph, rotation: Rotation) -> Self {
        let turns = Self::upright(glyph) + rotation.degrees().unsigned_abs() as usize / 90;
        Self::ALL[turns % 4]
    }

    /// The turn that points `glyph` this way.
    pub fn rotation_for(self, glyph: SupplyGlyph) -> Rotation {
        let turns = (self as usize + 4 - Self::upright(glyph)) % 4;
        Rotation::from_degrees(turns as i32 * 90)
    }

    /// One world unit along the stem, away from the pin.
    pub const fn step(self) -> (f32, f32) {
        match self {
            Self::Up => (0.0, -1.0),
            Self::Right => (1.0, 0.0),
            Self::Down => (0.0, 1.0),
            Self::Left => (-1.0, 0.0),
        }
    }

    /// Whether the stem runs up or down the sheet.
    pub const fn is_vertical(self) -> bool {
        matches!(self, Self::Up | Self::Down)
    }
}

/// How a supply symbol is drawn. Ground keeps its own symbol.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum SupplyGlyph {
    /// A bar above the pin: a positive rail such as VDD.
    #[default]
    Bar,
    /// An arrow above the pin: a positive rail such as VCC.
    Arrow,
    /// A bar below the pin: a negative or return rail such as VSS or VEE.
    Down,
}

impl SupplyGlyph {
    pub const ALL: [Self; 3] = [Self::Bar, Self::Arrow, Self::Down];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Bar => "Bar",
            Self::Arrow => "Arrow",
            Self::Down => "Negative bar",
        }
    }

    /// The glyph a rail is drawn with by convention: VSS, VEE and a negative
    /// name point down, VCC takes the arrow, anything else the bar.
    pub fn for_name(name: &str) -> Self {
        let name = name.trim().trim_end_matches('!').to_ascii_uppercase();
        if name.starts_with("VSS") || name.starts_with("VEE") || name.starts_with("V-") {
            Self::Down
        } else if name.starts_with("VCC") {
            Self::Arrow
        } else {
            Self::Bar
        }
    }
}

/// Which side of its point a net label's name stands on.
///
/// A label placed here reads away from the pin or wire end it is put on
/// ([`super::label_side`]), and to the right of its point anywhere else,
/// unless something already stands there: it then takes a side that is
/// clear. A
/// label imported from a drawing that says which way its name runs keeps
/// that side, so the name stays clear of what the source drawing kept it
/// clear of. An off-sheet connector's flag runs from the point on the line of
/// its wire instead ([`Self::along_wire`]).
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum NetLabelSide {
    /// Above the line through the point, reading away to the right.
    #[default]
    Right,
    /// Above the line through the point, ending short of it on the left.
    Left,
    /// Centred over the point.
    Above,
    /// Centred under the point.
    Below,
    /// Under the line through the point, reading away to the right: beside
    /// a wire that runs on down from a pin.
    BelowRight,
    /// Under the line through the point, ending short of it on the left.
    BelowLeft,
    /// Read upward, on the line through the point, starting past it: a
    /// drawing's flag on the top end of a vertical wire.
    RisingAbove,
    /// Read upward, on the line through the point, ending short of it: a
    /// drawing's flag on the bottom end of a vertical wire.
    RisingBelow,
    /// Read upward, centred to the left of the point: a drawing's flag on
    /// the middle of a vertical wire.
    RisingBeside,
}

impl NetLabelSide {
    fn is_right(&self) -> bool {
        *self == Self::Right
    }

    /// The way a flag on this side runs from its point, on the line of its
    /// wire: `Right`, `Left`, `Above` or `Below`.
    #[must_use]
    pub const fn along_wire(self) -> Self {
        match self {
            Self::Right | Self::BelowRight => Self::Right,
            Self::Left | Self::BelowLeft => Self::Left,
            Self::Above | Self::RisingAbove | Self::RisingBeside => Self::Above,
            Self::Below | Self::RisingBelow => Self::Below,
        }
    }

    /// Whether a flag on this side runs up or down from its point.
    #[must_use]
    pub const fn is_up_or_down(self) -> bool {
        matches!(self.along_wire(), Self::Above | Self::Below)
    }

    /// Whether a name on this side reads upward rather than level.
    #[must_use]
    pub const fn reads_upward(self) -> bool {
        matches!(
            self,
            Self::RisingAbove | Self::RisingBelow | Self::RisingBeside
        )
    }
}

impl NetLabelKind {
    /// A supply symbol drawn with `glyph`, standing as the glyph stands.
    pub const fn supply(glyph: SupplyGlyph) -> Self {
        Self::Supply {
            glyph,
            rotation: Rotation::R0,
        }
    }

    /// The way a supply symbol's stem points, or `None` for any other label.
    pub fn supply_direction(self) -> Option<SupplyDirection> {
        match self {
            Self::Supply { glyph, rotation } => Some(SupplyDirection::of(glyph, rotation)),
            Self::Local | Self::OffSheet { .. } => None,
        }
    }

    /// A supply symbol's glyph, or `None` for any other label.
    pub const fn supply_glyph(self) -> Option<SupplyGlyph> {
        match self {
            Self::Supply { glyph, .. } => Some(glyph),
            Self::Local | Self::OffSheet { .. } => None,
        }
    }

    /// The declarable off-sheet directions, in the order every surface offers
    /// them. The enum itself belongs to the design-management model, so the
    /// product's ordering and wording for it live beside the label kind.
    pub const DIRECTIONS: [CrossSheetPortDirection; 4] = [
        CrossSheetPortDirection::Input,
        CrossSheetPortDirection::Output,
        CrossSheetPortDirection::InOut,
        CrossSheetPortDirection::Supply,
    ];

    /// Human-readable direction copy shared by the placement dialog and the
    /// canvas accessibility description.
    pub const fn direction_label(direction: CrossSheetPortDirection) -> &'static str {
        match direction {
            CrossSheetPortDirection::Input => "input",
            CrossSheetPortDirection::Output => "output",
            CrossSheetPortDirection::InOut => "bidirectional",
            CrossSheetPortDirection::Supply => "supply",
        }
    }

    /// Whether this is an off-sheet connector, which draws a flag.
    pub const fn is_off_sheet(self) -> bool {
        matches!(self, Self::OffSheet { .. })
    }

    /// The declared direction, or `None` for a label that makes no cross-sheet
    /// claim.
    pub const fn off_sheet_direction(self) -> Option<CrossSheetPortDirection> {
        match self {
            // A supply joins by being global, not by a sheet-to-sheet claim.
            Self::Local | Self::Supply { .. } => None,
            Self::OffSheet { direction } => Some(direction),
        }
    }
}

/// Net label for naming nodes in the schematic
///
/// Net labels assign symbolic names to circuit nodes (e.g., "VCC", "GND", "OUT").
/// In SPICE netlists, all points with the same label are electrically connected.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NetLabel {
    /// Unique identifier
    pub id: u64,

    /// Position on grid
    pub pos: Point,

    /// Net name (e.g., "VCC", "GND", "OUT")
    pub name: String,

    /// Cross-sheet declaration. Projects written before off-sheet connectors
    /// existed carry no such field and load as ordinary local labels.
    #[serde(default)]
    pub kind: NetLabelKind,

    /// Which side of its point the name stands on. A supply symbol's name
    /// follows its glyph instead.
    #[serde(default, skip_serializing_if = "NetLabelSide::is_right")]
    pub side: NetLabelSide,

    /// A fixed lettering offset from the chosen side. None lets the editor
    /// choose a side. The electrical attachment is always pos.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_offset: Option<Point>,

    /// What the label draws at its point.
    #[serde(default, skip_serializing_if = "NetLabelDrawing::is_native")]
    pub drawing: NetLabelDrawing,
}

/// What a net label draws, which never touches the net it names.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum NetLabelDrawing {
    /// RSpice's own label: its attachment mark and name, and a rail's symbol.
    #[default]
    Native,
    /// A flag from another tool's drawing: the name at the wire end and
    /// nothing else, at the size that drawing letters it, in percent of an
    /// imported drawing's standard lettering. A name `over_wire` stands on
    /// the wire from its point, as KiCad letters a label; otherwise it is
    /// centred on the wire's line just past the point, as LTspice letters
    /// a flag.
    Lettered { size_percent: u16, over_wire: bool },
    /// A global label from KiCad's drawing: the name inside a flag, as an
    /// off-sheet connector's is, with the outline and at the size that
    /// drawing gives it.
    Outlined {
        size_percent: u16,
        outline: LabelOutline,
    },
    /// A pin another tool's drawing leaves open and its simulator ties to
    /// this net: the open-pin square and nothing else.
    OpenPin,
    /// A power symbol from KiCad's drawing: the strokes and filled shapes
    /// the symbol draws, and the name where the symbol letters its value.
    Artwork(Box<LabelArtwork>),
}

/// What a power symbol from another tool's drawing draws for the label that
/// names its net, in [`ARTWORK_UNITS_PER_WORLD`]ths of a world unit from the
/// label's point: a mil on KiCad's sheet, fine enough for its curves.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct LabelArtwork {
    /// Runs of strokes, each through its points in turn.
    pub strokes: Vec<Vec<Point>>,
    /// The shapes filled with the label's ink, as triangles; a stroke
    /// outlines each shape too.
    pub fills: Vec<[Point; 3]>,
    /// Where the name stands; `None` when the drawing hides it.
    pub name: Option<ArtworkName>,
}

/// How many units of a [`LabelArtwork`] make a world unit.
pub const ARTWORK_UNITS_PER_WORLD: i32 = 10;

/// Where and how a power symbol letters its net's name, as the drawing
/// letters the symbol's value.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct ArtworkName {
    /// The point the name stands on.
    pub at: Point,
    /// The lettering in percent of an imported drawing's standard size.
    pub size_percent: u16,
    /// Which edge of the name stands on the point along its run.
    pub along: TextEdge,
    /// Which edge of the name stands on the point across its run.
    pub across: TextEdge,
    /// The name reads upward, its top to the left.
    pub upward: bool,
}

/// The outline KiCad draws round a global label's name: a box with an arrow
/// at the label's point for an input, at its far end for an output, at both
/// for a bidirectional or tri-state signal, and none for a passive one.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum LabelOutline {
    Input,
    Output,
    Bidirectional,
    TriState,
    Passive,
}

impl NetLabelDrawing {
    pub fn is_native(&self) -> bool {
        *self == Self::Native
    }
}

impl NetLabel {
    /// Create a new net label
    pub fn new(id: u64, pos: Point, name: impl Into<String>) -> Self {
        Self {
            id,
            pos,
            name: name.into(),
            kind: NetLabelKind::Local,
            side: NetLabelSide::Right,
            text_offset: None,
            drawing: NetLabelDrawing::Native,
        }
    }

    /// Create a net label that declares its name continues on another sheet.
    pub fn off_sheet(
        id: u64,
        pos: Point,
        name: impl Into<String>,
        direction: CrossSheetPortDirection,
    ) -> Self {
        Self {
            id,
            pos,
            name: name.into(),
            kind: NetLabelKind::OffSheet { direction },
            side: NetLabelSide::Right,
            text_offset: None,
            drawing: NetLabelDrawing::Native,
        }
    }

    /// Create a supply symbol: a rail declared global by placing it.
    pub fn supply(id: u64, pos: Point, name: impl Into<String>, glyph: SupplyGlyph) -> Self {
        Self {
            id,
            pos,
            name: name.into(),
            kind: NetLabelKind::supply(glyph),
            side: NetLabelSide::Right,
            text_offset: None,
            drawing: NetLabelDrawing::Native,
        }
    }

    /// The global this label declares, `!`-suffixed: a supply symbol always
    /// declares its rail; any other label only when its name ends in `!`.
    pub fn global_declaration(&self) -> Option<String> {
        let name = self.name.trim();
        match self.kind {
            NetLabelKind::Supply { .. } if !name.is_empty() => {
                Some(format!("{}!", name.trim_end_matches('!')))
            }
            _ if name.ends_with('!') => Some(name.to_owned()),
            _ => None,
        }
    }

    /// Validate a user-authored node name against the document's retained
    /// naming policy. This is the single authority used by editors and
    /// netlist generation, so a name accepted by the UI cannot later be
    /// rejected by the simulator pipeline.
    pub fn validate_name(
        name: &str,
        policy: super::document_policy::NetNamingPolicy,
    ) -> Result<(), &'static str> {
        if name.is_empty() {
            return Err("name is empty");
        }
        if name.chars().any(char::is_whitespace) {
            return Err("whitespace is not permitted");
        }
        if name.chars().any(char::is_control) {
            return Err("control characters are not permitted");
        }
        if policy == super::document_policy::NetNamingPolicy::StrictCaseSensitive
            && name.chars().any(|character| {
                !character.is_ascii_alphanumeric() && "_.$:/![]<>-".find(character).is_none()
            })
        {
            return Err(
                "Strict allows only A\u{2013}Z a\u{2013}z 0\u{2013}9 and _.$:/![]<>- in a name",
            );
        }
        // What a card cannot hold as one node ends the name or the card where
        // it stands, and the deck then fails without naming the label.
        if let Some(character) = name.chars().find(|name| !is_node_name_character(*name)) {
            return Err(match character {
                ',' => "the netlist cannot hold a comma in a name",
                ';' => "the netlist cannot hold a semicolon in a name",
                '=' => "the netlist cannot hold an equals sign in a name",
                '(' | ')' => "the netlist cannot hold a round bracket in a name",
                '{' | '}' => "the netlist cannot hold a brace in a name",
                '\'' | '"' => "the netlist cannot hold a quote in a name",
                _ => "the netlist cannot hold every character of it",
            });
        }
        if name.starts_with(['$', '/'])
            && comment_start(name, SourceKind::Included).is_some_and(|start| start == 0)
        {
            return Err("a name that starts with $ or // starts a comment in the netlist");
        }
        let opens = name
            .chars()
            .filter(|character| matches!(character, '[' | '<'))
            .count();
        let closes = name
            .chars()
            .filter(|character| matches!(character, ']' | '>'))
            .count();
        if opens != closes {
            return Err("bus delimiters are unbalanced");
        }
        Ok(())
    }

    /// Check if this label names the simulation reference node.
    ///
    /// The alias set is the product's one ground authority, so the canvas, the
    /// checker and the engine cannot disagree about which labels are node `0`.
    /// `VSS` and `VEE` are supply rails and answer `false`.
    pub fn is_ground(&self) -> bool {
        super::ground_names::is_ground_reference(&self.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::document_policy::NetNamingPolicy;

    #[test]
    fn name_validation_matches_document_policy_and_spice_punctuation() {
        assert!(NetLabel::validate_name("0", NetNamingPolicy::StrictCaseSensitive).is_ok());
        assert!(NetLabel::validate_name("afe.out:3", NetNamingPolicy::StrictCaseSensitive).is_ok());
        assert!(NetLabel::validate_name("DATA[7]", NetNamingPolicy::StrictCaseSensitive).is_ok());
        assert!(
            NetLabel::validate_name("unicode_δ", NetNamingPolicy::StrictCaseSensitive).is_err()
        );
        assert!(
            NetLabel::validate_name("unicode_δ", NetNamingPolicy::SpiceCompatibleRelaxed).is_ok()
        );
        assert!(
            NetLabel::validate_name("DATA[7", NetNamingPolicy::SpiceCompatibleRelaxed).is_err()
        );
        assert!(
            NetLabel::validate_name("two nodes", NetNamingPolicy::SpiceCompatibleRelaxed).is_err()
        );
    }

    /// A label is refused where a deck would end the name or the card on it,
    /// and only there.
    #[test]
    fn a_name_the_netlist_cannot_hold_is_refused() {
        for policy in [
            NetNamingPolicy::StrictCaseSensitive,
            NetNamingPolicy::SpiceCompatibleRelaxed,
        ] {
            for refused in [
                "$N1", "//x", "a,b", "a;b", "a=b", "(a)", "{a}", "'a'", "\"a\"",
            ] {
                assert!(
                    NetLabel::validate_name(refused, policy).is_err(),
                    "{refused} under {policy:?}"
                );
            }
            let refusal = NetLabel::validate_name("a;b", policy).expect_err("a semicolon");
            let names_it = match policy {
                NetNamingPolicy::StrictCaseSensitive => "Strict allows only",
                NetNamingPolicy::SpiceCompatibleRelaxed => "a semicolon",
            };
            assert!(refusal.contains(names_it), "{refusal}");
            for held in ["3V3", "5V!", "$G_DPWR", "/clk", "N$1", "D[3]", "a//b"] {
                assert_eq!(NetLabel::validate_name(held, policy), Ok(()), "{held}");
            }
        }
        for held in ["IN+", "+V", "-V", "TC-HEATSINK", "~reset", "µC"] {
            assert_eq!(
                NetLabel::validate_name(held, NetNamingPolicy::SpiceCompatibleRelaxed),
                Ok(()),
                "{held}"
            );
        }
    }

    #[test]
    fn a_fixed_name_round_trips_with_its_electrical_anchor() {
        let mut label = NetLabel::new(5, Point::new(40, 20), "DATA");
        label.text_offset = Some(Point::new(-5, 15));
        let saved = serde_json::to_string(&label).unwrap();
        assert_eq!(serde_json::from_str::<NetLabel>(&saved).unwrap(), label);
    }

    #[test]
    fn a_label_written_before_off_sheet_connectors_loads_local_and_regains_the_field() {
        let legacy = r#"{"id":7,"pos":{"x":40,"y":-20},"name":"BIAS"}"#;
        let loaded: NetLabel = serde_json::from_str(legacy).expect("legacy label loads");
        assert_eq!(loaded, NetLabel::new(7, Point::new(40, -20), "BIAS"));
        assert_eq!(loaded.kind, NetLabelKind::Local);

        let round_tripped = serde_json::to_string(&loaded).expect("label serializes");
        assert!(
            round_tripped.contains("\"kind\":\"local\""),
            "re-serialized label must state its kind: {round_tripped}"
        );
        assert_eq!(
            serde_json::from_str::<NetLabel>(&round_tripped).expect("round trip"),
            loaded
        );
    }

    #[test]
    fn an_off_sheet_connector_carries_its_direction_through_serde() {
        let connector =
            NetLabel::off_sheet(9, Point::new(0, 0), "BIAS", CrossSheetPortDirection::Output);
        assert_eq!(
            connector.kind.off_sheet_direction(),
            Some(CrossSheetPortDirection::Output)
        );
        assert_eq!(
            NetLabel::new(9, Point::new(0, 0), "BIAS").kind,
            NetLabelKind::Local
        );
        assert_eq!(
            NetLabel::new(9, Point::new(0, 0), "BIAS")
                .kind
                .off_sheet_direction(),
            None
        );

        let encoded = serde_json::to_string(&connector).expect("connector serializes");
        assert_eq!(
            serde_json::from_str::<NetLabel>(&encoded).expect("connector round trips"),
            connector
        );
    }
}

// =============================================================================
// Junction
// =============================================================================

/// Explicit wire junction point
///
/// In standard simulators, crossing wires are NOT electrically connected
/// unless an explicit junction exists. Junctions are created by:
/// - Clicking on a wire crossing point
/// - Ending a wire on an existing wire
/// - Manually placing a junction at a point where 3+ wires should meet
///
/// Junctions visually appear as small filled dots at the connection point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Junction {
    /// Unique identifier
    pub id: u64,

    /// Position on grid
    pub pos: Point,
}

impl Junction {
    /// Create a new junction
    pub fn new(id: u64, pos: Point) -> Self {
        Self { id, pos }
    }
}

// =============================================================================
// Tests
// =============================================================================
