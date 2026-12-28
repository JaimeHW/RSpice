//! The commands the design feature declares, as the registry lists them:
//! so far the Stimulus Library's verbs, the dialogs the Design, Edit and
//! View menus open over the schematic, the schematic's placements, the
//! canvas's select tool, grid and Fit content, the moves up and down the
//! hierarchy, the design checks with their results' tour and clear, the
//! schematic's annotations, the selection's turns, flips, layouts and snaps,
//! the collinear join, the project's standard-value series, selecting by
//! kind and the selection filter, Move, Stretch and Create array, the symbol swap and the interface
//! update, Highlight net and Properties, and the symbol editor's tools, pin
//! turns, contract update and save with the way into and out of an in-place
//! symbol edit.
//!
//! What each command does is the feature's own; what it declares here is all
//! the shell's order, menus, palette and shortcut profile read of it.

use egui::Key;
use rspice_design::schematic::select_same::SameCriterion;
use rspice_vocabulary::quantity::ESeries;

use crate::schematic::view::sheet_visibility::{SchematicObjectKind, SelectionFilterKind};
use crate::state::command_catalog::{
    CommandKey, CommandPlatform, ShortcutBinding, ShortcutChord, ShortcutContext, ShortcutKind,
};
use crate::workbench::SymbolGridSpacing;
use crate::workbench::framework::command_registry::{CommandFlags, CommandOwner, CommandSpec};

/// One command of the design feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesignCommand {
    /// Create a stimulus and select it.
    NewStimulusDefinition,
    /// Copy the selected stimulus into an editable duplicate.
    DuplicateStimulusDefinition,
    /// Remove the selected stimulus, asking first when sources follow it.
    DeleteStimulusDefinition,
    /// Arm a placement whose source follows the selected stimulus.
    PlaceSourceFromDefinition,
    /// Open the Use half of the stimulus link dialog over the selected source.
    UseStimulusOnSource,
    /// Show the stimulus the selected source follows in the Stimulus Library.
    OpenSourceStimulus,
    /// Give the selected follower its stimulus's values as its own.
    MakeSourceLocalCopy,
    /// Open the Save half of the stimulus link dialog over the selected
    /// source.
    SaveSourceAsStimulus,
    /// Bring every stimulus in a stimulus file into the library.
    ImportStimuli,
    /// Write the selected stimuli to a stimulus file.
    ExportStimuli,
    /// List another project's stimuli to pick and copy into the library.
    CopyStimuliFromProject,
    /// Open Grid, snap and wire routing.
    GridSnapRouting,
    /// Open Display options.
    VisibilityOptions,
    /// Open Bulk edit over the selection.
    SelectionBulkEdit,
    /// Open Design rule setup.
    RuleSetup,
    /// Rename the one selected object.
    RenameSelection,
    /// Open Cell parameters on the cell in front: what each placed copy of
    /// it can set.
    CellParameters,
    /// Open Renumber parts over the drawing in front.
    RenumberParts,
    /// Preview automatic label repairs and the remaining layout warnings.
    CleanUpSchematic,
    /// Open Replace instance on the selected instance.
    ReplaceInstance,
    /// Open Create hierarchy over the selection.
    CreateHierarchy,
    /// Open Symbol for subcircuit on one of the project's subcircuits,
    /// ending with the new part on the cursor in the drawing in front.
    SymbolForSubcircuit,
    /// Open Import LTspice symbol: a vendor's `.asy` made into a cell bound
    /// to the subcircuit it names.
    ImportLtspiceSymbol,
    /// Bring Find forward with its Replace row unfolded.
    FindReplace,
    /// Show the next hit of what the Navigator's search box finds.
    FindNext,
    /// Show the hit before the one in view.
    FindPrevious,
    /// Pick an instance from the component shelf.
    PlaceInstance,
    /// Arm the wire tool.
    PlaceWire,
    /// Arm the bus tool.
    PlaceBus,
    /// Open Place bus tap.
    PlaceBusTap,
    /// Arm the junction tool.
    PlaceJunction,
    /// Arm the no-connect tool, which marks a clicked pin as meant to stay
    /// open or clears its mark.
    PlaceNoConnect,
    /// Arm the net label tool.
    PlaceLabel,
    /// Arm the off-sheet connector tool.
    PlaceOffSheetConnector,
    /// Arm the probe tool.
    PlaceProbe,
    /// Open Create pins.
    PlacePin,
    /// Open Place text or note.
    PlaceText,
    /// Open Place text or note with its kind set to SPICE directive.
    PlaceSpiceDirective,
    /// Arm the rectangle shape tool.
    PlaceRectangle,
    /// Arm the line shape tool.
    PlaceLine,
    /// Arm the polygon shape tool.
    PlacePolygon,
    /// Arm the arc shape tool.
    PlaceArc,
    /// Arm the resistor placement.
    PlaceResistor,
    /// Arm the capacitor placement.
    PlaceCapacitor,
    /// Arm the inductor placement.
    PlaceInductor,
    /// Arm the diode placement.
    PlaceDiode,
    /// Arm the ground placement.
    PlaceGround,
    /// Arm the voltage source placement.
    PlaceVoltageSource,
    /// Arm the current source placement.
    PlaceCurrentSource,
    /// Arm the select tool on the schematic or the symbol in front.
    SelectTool,
    /// Fit the schematic's content, rather than its drawing sheet, to the
    /// canvas.
    FitSchematicContent,
    /// Step the canvas grid on: the schematic's through its styles, the
    /// symbol editor's on or off.
    CycleGrid,
    /// Draw the schematic grid as dots.
    GridDots,
    /// Draw the schematic grid as lines.
    GridLines,
    /// Draw no schematic grid.
    GridOff,
    /// Return to the parent of the occurrence in front.
    AscendHierarchy,
    /// Open Descend with options on the selected instance.
    DescendHierarchy,
    /// Direct edit-in-place hierarchy gesture used by the toolbar and
    /// Shift+E. Descend with options above owns the explicit transaction.
    DescendHierarchyDirect,
    /// Withdraw the last check's results.
    ClearChecks,
    /// Step the finding tour forward.
    NextViolation,
    /// Step the finding tour back.
    PreviousViolation,
    /// Show or hide the DC operating point on the schematic.
    AnnotateOperatingPoint,
    /// Show or hide the transient's voltages at results cursor A on the
    /// schematic.
    AnnotateTransientVoltages,
    /// The open cellview's own findings: what an author runs while drawing.
    /// A symbol view checks its pins against the cell's interface.
    CheckCellview,
    /// The whole design, walked from the simulation root under its
    /// configuration, with every cellview of the project's own libraries the
    /// walk never reaches.
    CheckDesign,
    /// Turn the selection a quarter clockwise: what floats under the
    /// pointer, the schematic's selection, or a symbol's pins and shapes.
    RotateSelection,
    /// Turn the selection a quarter counter-clockwise.
    RotateSelectionCounterClockwise,
    /// Mirror the selection about a vertical axis.
    MirrorSelectionHorizontal,
    /// Mirror the selection about a horizontal axis.
    MirrorSelectionVertical,
    /// Line the selection up on its left edges.
    AlignSelectionLeft,
    /// Line the selection up on its horizontal centers.
    AlignSelectionCenter,
    /// Line the selection up on its right edges.
    AlignSelectionRight,
    /// Line the selection up on its top edges.
    AlignSelectionTop,
    /// Line the selection up on its vertical centers.
    AlignSelectionMiddle,
    /// Line the selection up on its bottom edges.
    AlignSelectionBottom,
    /// Space the selection evenly from left to right.
    DistributeSelectionHorizontal,
    /// Space the selection evenly from top to bottom.
    DistributeSelectionVertical,
    /// Move every selected object's anchor to the nearest grid point.
    SnapSelectionToGrid,
    /// Return each selected part's name and value to where the layout
    /// places them.
    ResetLabelPosition,
    /// Snap each selected resistor, capacitor and inductor to the nearest
    /// value of the project's preferred-number series.
    SnapToStandardValue,
    /// Choose the preferred-number series the project's values step along.
    SetStandardValueSeries(ESeries),
    /// Lay the active sheet's wires that run on one line, end to end or
    /// overlapping, as one wire each.
    JoinCollinearWires,
    /// Align matching terminals of two facing blocks.
    AlignMatchingPins,
    /// Reposition crowded names without changing their electrical anchors.
    ArrangeNetLabels,
    /// Select every object of one kind on the active sheet in place of the
    /// selection.
    SelectOfKind(SchematicObjectKind),
    /// Let a click, a box and Select all take one kind of object, or keep it
    /// out: the schematic's selection filter.
    SelectionFilter(SelectionFilterKind),
    /// Select every object on the active sheet that is the same as one
    /// object, by one criterion, in place of the selection: the object the
    /// menu was opened on, else the one selected, else the one under the
    /// pointer.
    SelectSame(SameCriterion),
    /// List in Find every object of the design that is the same as that
    /// object: a part's cell and value, a net label's name.
    FindSameInDesign,
    /// Open the properties of what is selected: the one object's form, one
    /// form over several instances, or the symbol's Inspector.
    ObjectProperties,
    /// Arm Move on the selection.
    MoveSelection,
    /// Arm Stretch on the selected segment or control point.
    StretchSelection,
    /// Open Create array over the selection.
    ArraySelection,
    /// Draw the selected parts, or the whole sheet, with RSpice's own symbols
    /// instead of the artwork their drawing brought.
    SwapToRSpiceSymbols,
    /// Re-place a stale instance on its own master: same cell, the interface
    /// the master presents now. It is a degenerate replacement, which is why
    /// it sits beside [`Self::ReplaceInstance`] rather than in a repair
    /// vocabulary of its own.
    UpdateInstanceInterface,
    /// Re-place every stale instance of the open drawing on its own master,
    /// as one undo step: the update above, for each instance whose master's
    /// interface moved on, without selecting them one by one.
    UpdateAllInstanceInterfaces,
    /// Light the net the selection is on.
    HighlightNet,
    /// The symbol canvas's pin tool.
    SymbolPinTool,
    /// The symbol canvas's line tool.
    SymbolPolylineTool,
    /// The symbol canvas's rectangle tool.
    SymbolRectangleTool,
    /// The symbol canvas's circle tool.
    SymbolCircleTool,
    /// The symbol canvas's arc tool.
    SymbolArcTool,
    /// The symbol canvas's polygon tool.
    SymbolPolygonTool,
    /// The symbol canvas's text tool.
    SymbolTextTool,
    /// Bring the symbol's pins back into agreement with the interface its
    /// schematic declares.
    SymbolUpdatePinsFromContract,
    /// Declare a schematic port for each of the symbol's pins its schematic
    /// lacks: the other direction of the pin reconciliation.
    SymbolCreateSchematicPins,
    /// Turn snapping to the symbol grid on or off.
    SymbolSnapToGrid,
    /// Draw the symbol grid, and snap body art to it, at this pitch.
    SymbolGridSpacing(SymbolGridSpacing),
    /// Edit the selected instance's symbol master where the instance stands
    /// on its parent schematic.
    EditSymbolInPlace,
    /// Leave an in-place symbol edit for the parent schematic.
    ExitSymbolInPlace,
}

const EVERYWHERE: &[CommandPlatform] = &CommandPlatform::ALL;
const DESKTOP_BROWSER: &[CommandPlatform] = CommandPlatform::DESKTOPS_AND_BROWSERS;

const fn primary(chord: ShortcutChord, platforms: &'static [CommandPlatform]) -> ShortcutBinding {
    ShortcutBinding {
        chord,
        platforms,
        kind: ShortcutKind::Primary,
    }
}

const fn alternate(chord: ShortcutChord, platforms: &'static [CommandPlatform]) -> ShortcutBinding {
    ShortcutBinding {
        chord,
        platforms,
        kind: ShortcutKind::Alternate,
    }
}

const fn chord(
    key: Key,
    primary_modifier: bool,
    alt: bool,
    shift: bool,
    label: &'static str,
) -> ShortcutChord {
    ShortcutChord::new(key, primary_modifier, alt, shift, label)
}

const NONE: &[ShortcutBinding] = &[];
// KiCad's key for lighting a net.
const HIGHLIGHT_NET: &[ShortcutBinding] = &[primary(
    chord(Key::Backtick, false, false, false, "`"),
    EVERYWHERE,
)];
const STIMULUS: &str = "Stimulus";
const RENAME_SELECTION: &[ShortcutBinding] = &[primary(
    chord(Key::F2, false, false, false, "F2"),
    DESKTOP_BROWSER,
)];
// A browser keeps Ctrl+H for its history, so there the menu reaches it.
// Command+H hides a Mac's application, where Replace is Option+Command+F.
const FIND_REPLACE: &[ShortcutBinding] = &[
    primary(
        chord(Key::H, true, false, false, "Ctrl+H"),
        CommandPlatform::WINDOWS_AND_LINUX,
    ),
    primary(
        chord(Key::F, true, true, false, "\u{2325}\u{2318}F"),
        CommandPlatform::MAC,
    ),
];
// KiCad's Find steps through its hits on F3 and Shift+F3, as most editors do.
const FIND_NEXT: &[ShortcutBinding] = &[primary(
    chord(Key::F3, false, false, false, "F3"),
    DESKTOP_BROWSER,
)];
const FIND_PREVIOUS: &[ShortcutBinding] = &[primary(
    chord(Key::F3, false, false, true, "Shift+F3"),
    DESKTOP_BROWSER,
)];
const PLACE_INSTANCE: &[ShortcutBinding] = &[primary(
    chord(Key::I, false, false, true, "Shift+I"),
    EVERYWHERE,
)];
const PLACE_WIRE: &[ShortcutBinding] =
    &[primary(chord(Key::W, false, false, false, "W"), EVERYWHERE)];
const PLACE_BUS: &[ShortcutBinding] =
    &[primary(chord(Key::B, false, false, false, "B"), EVERYWHERE)];
const PLACE_BUS_TAP: &[ShortcutBinding] =
    &[primary(chord(Key::T, false, false, false, "T"), EVERYWHERE)];
const PLACE_JUNCTION: &[ShortcutBinding] =
    &[primary(chord(Key::J, false, false, false, "J"), EVERYWHERE)];
// KiCad's no-connect key, Q, is Properties here; X is free and is the mark.
const PLACE_NO_CONNECT: &[ShortcutBinding] =
    &[primary(chord(Key::X, false, false, false, "X"), EVERYWHERE)];
const PLACE_LABEL: &[ShortcutBinding] =
    &[primary(chord(Key::N, false, false, false, "N"), EVERYWHERE)];
const PLACE_PROBE: &[ShortcutBinding] =
    &[primary(chord(Key::P, false, false, false, "P"), EVERYWHERE)];
const PLACE_TEXT: &[ShortcutBinding] = &[primary(
    chord(Key::T, false, false, true, "Shift+T"),
    EVERYWHERE,
)];
// LTspice's directive key is S, which is Stretch here; Shift+S keeps it near,
// as Shift+T is text and Shift+P pins.
const PLACE_SPICE_DIRECTIVE: &[ShortcutBinding] = &[primary(
    chord(Key::S, false, false, true, "Shift+S"),
    EVERYWHERE,
)];
const PLACE_PIN: &[ShortcutBinding] = &[primary(
    chord(Key::P, false, false, true, "Shift+P"),
    EVERYWHERE,
)];
const PLACE_RESISTOR: &[ShortcutBinding] =
    &[primary(chord(Key::R, false, false, false, "R"), EVERYWHERE)];
const PLACE_CAPACITOR: &[ShortcutBinding] =
    &[primary(chord(Key::C, false, false, false, "C"), EVERYWHERE)];
const PLACE_INDUCTOR: &[ShortcutBinding] =
    &[primary(chord(Key::L, false, false, false, "L"), EVERYWHERE)];
const PLACE_DIODE: &[ShortcutBinding] =
    &[primary(chord(Key::D, false, false, false, "D"), EVERYWHERE)];
const PLACE_GROUND: &[ShortcutBinding] = &[primary(
    chord(Key::G, false, false, true, "Shift+G"),
    EVERYWHERE,
)];
const PLACE_VOLTAGE_SOURCE: &[ShortcutBinding] =
    &[primary(chord(Key::V, false, false, false, "V"), EVERYWHERE)];
const PLACE_CURRENT_SOURCE: &[ShortcutBinding] =
    &[primary(chord(Key::I, false, false, false, "I"), EVERYWHERE)];
const FIT_SCHEMATIC_CONTENT: &[ShortcutBinding] = &[primary(
    chord(Key::F, false, false, true, "Shift+F"),
    EVERYWHERE,
)];
const CYCLE_GRID: &[ShortcutBinding] =
    &[primary(chord(Key::G, false, false, false, "G"), EVERYWHERE)];
const ASCEND_HIERARCHY: &[ShortcutBinding] = &[primary(
    chord(Key::H, false, false, true, "Shift+H"),
    EVERYWHERE,
)];
const DESCEND_HIERARCHY: &[ShortcutBinding] =
    &[primary(chord(Key::H, false, false, false, "H"), EVERYWHERE)];
const DESCEND_HIERARCHY_DIRECT: &[ShortcutBinding] = &[primary(
    chord(Key::E, false, false, true, "Shift+E"),
    EVERYWHERE,
)];
const NEXT_VIOLATION: &[ShortcutBinding] = &[
    primary(
        chord(Key::CloseBracket, false, false, false, "]"),
        EVERYWHERE,
    ),
    alternate(chord(Key::F8, false, false, false, "F8"), EVERYWHERE),
];
const PREVIOUS_VIOLATION: &[ShortcutBinding] = &[
    primary(
        chord(Key::OpenBracket, false, false, false, "["),
        EVERYWHERE,
    ),
    alternate(chord(Key::F8, false, false, true, "Shift+F8"), EVERYWHERE),
];
const CHECK_CELLVIEW: &[ShortcutBinding] = &[primary(
    chord(Key::E, true, false, false, "Ctrl+E"),
    EVERYWHERE,
)];
// The turns and flips act on whatever is selected in a schematic, testbench
// or symbol canvas, so their chords hold in all three.
const ROTATE_SELECTION: &[ShortcutBinding] = &[primary(
    chord(Key::R, true, false, false, "Ctrl+R"),
    EVERYWHERE,
)];
const ROTATE_SELECTION_CCW: &[ShortcutBinding] = &[primary(
    chord(Key::R, true, false, true, "Ctrl+Shift+R"),
    EVERYWHERE,
)];
// Command+M minimizes a Mac's window, so the flips are on Control there.
const MIRROR_SELECTION_HORIZONTAL: &[ShortcutBinding] = &[
    primary(
        chord(Key::M, true, false, false, "Ctrl+M"),
        CommandPlatform::ALL_BUT_MACS,
    ),
    primary(
        chord(Key::M, false, false, false, "\u{2303}M").with_control(),
        CommandPlatform::MAC_AND_ITS_BROWSER,
    ),
];
const MIRROR_SELECTION_VERTICAL: &[ShortcutBinding] = &[
    primary(
        chord(Key::M, true, false, true, "Ctrl+Shift+M"),
        CommandPlatform::ALL_BUT_MACS,
    ),
    primary(
        chord(Key::M, false, false, true, "\u{2303}\u{21E7}M").with_control(),
        CommandPlatform::MAC_AND_ITS_BROWSER,
    ),
];
const OBJECT_PROPERTIES: &[ShortcutBinding] =
    &[primary(chord(Key::Q, false, false, false, "Q"), EVERYWHERE)];
const MOVE_SELECTION: &[ShortcutBinding] =
    &[primary(chord(Key::M, false, false, false, "M"), EVERYWHERE)];
const STRETCH_SELECTION: &[ShortcutBinding] =
    &[primary(chord(Key::S, false, false, false, "S"), EVERYWHERE)];
const SYMBOL_PIN: &[ShortcutBinding] =
    &[primary(chord(Key::P, false, false, false, "P"), EVERYWHERE)];
const SYMBOL_POLYLINE: &[ShortcutBinding] =
    &[primary(chord(Key::L, false, false, false, "L"), EVERYWHERE)];
const SYMBOL_RECTANGLE: &[ShortcutBinding] =
    &[primary(chord(Key::R, false, false, false, "R"), EVERYWHERE)];
const SYMBOL_CIRCLE: &[ShortcutBinding] =
    &[primary(chord(Key::C, false, false, false, "C"), EVERYWHERE)];
const SYMBOL_ARC: &[ShortcutBinding] =
    &[primary(chord(Key::A, false, false, false, "A"), EVERYWHERE)];
// G is the grid in every canvas, so the polygon is the line tool's shifted key.
const SYMBOL_POLYGON: &[ShortcutBinding] = &[primary(
    chord(Key::L, false, false, true, "Shift+L"),
    EVERYWHERE,
)];
const SYMBOL_TEXT: &[ShortcutBinding] =
    &[primary(chord(Key::T, false, false, false, "T"), EVERYWHERE)];
// Virtuoso's Edit In Place key: X, with Shift as the schematic's other
// hierarchy keys (Shift+E descends, Shift+H returns) take it.
const EDIT_SYMBOL_IN_PLACE: &[ShortcutBinding] = &[primary(
    chord(Key::X, false, false, true, "Shift+X"),
    EVERYWHERE,
)];
// Return leaves an in-place symbol edit, as Esc does once nothing is in flight.
const EXIT_SYMBOL_IN_PLACE: &[ShortcutBinding] = &[primary(
    chord(Key::Enter, false, false, false, "Enter"),
    EVERYWHERE,
)];

impl DesignCommand {
    /// Every command the registry lists, in the feature's own order.
    pub const ALL: [Self; 130] = [
        Self::NewStimulusDefinition,
        Self::DuplicateStimulusDefinition,
        Self::DeleteStimulusDefinition,
        Self::PlaceSourceFromDefinition,
        Self::UseStimulusOnSource,
        Self::OpenSourceStimulus,
        Self::MakeSourceLocalCopy,
        Self::SaveSourceAsStimulus,
        Self::ImportStimuli,
        Self::ExportStimuli,
        Self::CopyStimuliFromProject,
        Self::GridSnapRouting,
        Self::VisibilityOptions,
        Self::SelectionBulkEdit,
        Self::RuleSetup,
        Self::RenameSelection,
        Self::CellParameters,
        Self::RenumberParts,
        Self::CleanUpSchematic,
        Self::ReplaceInstance,
        Self::CreateHierarchy,
        Self::SymbolForSubcircuit,
        Self::ImportLtspiceSymbol,
        Self::FindReplace,
        Self::FindNext,
        Self::FindPrevious,
        Self::PlaceInstance,
        Self::PlaceWire,
        Self::PlaceBus,
        Self::PlaceBusTap,
        Self::PlaceJunction,
        Self::PlaceNoConnect,
        Self::PlaceLabel,
        Self::PlaceOffSheetConnector,
        Self::PlaceProbe,
        Self::PlacePin,
        Self::PlaceText,
        Self::PlaceSpiceDirective,
        Self::PlaceRectangle,
        Self::PlaceLine,
        Self::PlacePolygon,
        Self::PlaceArc,
        Self::PlaceResistor,
        Self::PlaceCapacitor,
        Self::PlaceInductor,
        Self::PlaceDiode,
        Self::PlaceGround,
        Self::PlaceVoltageSource,
        Self::PlaceCurrentSource,
        Self::SelectTool,
        Self::FitSchematicContent,
        Self::CycleGrid,
        Self::GridDots,
        Self::GridLines,
        Self::GridOff,
        Self::AscendHierarchy,
        Self::DescendHierarchy,
        Self::DescendHierarchyDirect,
        Self::ClearChecks,
        Self::NextViolation,
        Self::PreviousViolation,
        Self::AnnotateOperatingPoint,
        Self::AnnotateTransientVoltages,
        Self::CheckCellview,
        Self::CheckDesign,
        Self::RotateSelection,
        Self::RotateSelectionCounterClockwise,
        Self::MirrorSelectionHorizontal,
        Self::MirrorSelectionVertical,
        Self::AlignSelectionLeft,
        Self::AlignSelectionCenter,
        Self::AlignSelectionRight,
        Self::AlignSelectionTop,
        Self::AlignSelectionMiddle,
        Self::AlignSelectionBottom,
        Self::DistributeSelectionHorizontal,
        Self::DistributeSelectionVertical,
        Self::SnapSelectionToGrid,
        Self::ResetLabelPosition,
        Self::SnapToStandardValue,
        Self::SetStandardValueSeries(ESeries::E6),
        Self::SetStandardValueSeries(ESeries::E12),
        Self::SetStandardValueSeries(ESeries::E24),
        Self::SetStandardValueSeries(ESeries::E48),
        Self::SetStandardValueSeries(ESeries::E96),
        Self::SetStandardValueSeries(ESeries::E192),
        Self::JoinCollinearWires,
        Self::AlignMatchingPins,
        Self::ArrangeNetLabels,
        Self::SelectOfKind(SchematicObjectKind::Instances),
        Self::SelectOfKind(SchematicObjectKind::Wires),
        Self::SelectOfKind(SchematicObjectKind::NetLabels),
        Self::SelectOfKind(SchematicObjectKind::Pins),
        Self::SelectOfKind(SchematicObjectKind::Text),
        Self::SelectOfKind(SchematicObjectKind::Shapes),
        Self::SelectionFilter(SelectionFilterKind::PartsAndPins),
        Self::SelectionFilter(SelectionFilterKind::WiresAndBuses),
        Self::SelectionFilter(SelectionFilterKind::NetLabels),
        Self::SelectionFilter(SelectionFilterKind::NotesShapesAndProbes),
        Self::SelectSame(SameCriterion::Cell),
        Self::SelectSame(SameCriterion::Value),
        Self::SelectSame(SameCriterion::Model),
        Self::SelectSame(SameCriterion::Name),
        Self::SelectSame(SameCriterion::Net),
        Self::SelectSame(SameCriterion::Kind),
        Self::FindSameInDesign,
        Self::ObjectProperties,
        Self::MoveSelection,
        Self::StretchSelection,
        Self::ArraySelection,
        Self::SwapToRSpiceSymbols,
        Self::UpdateInstanceInterface,
        Self::UpdateAllInstanceInterfaces,
        Self::HighlightNet,
        Self::SymbolPinTool,
        Self::SymbolPolylineTool,
        Self::SymbolRectangleTool,
        Self::SymbolCircleTool,
        Self::SymbolArcTool,
        Self::SymbolPolygonTool,
        Self::SymbolTextTool,
        Self::SymbolUpdatePinsFromContract,
        Self::SymbolCreateSchematicPins,
        Self::SymbolSnapToGrid,
        Self::SymbolGridSpacing(SymbolGridSpacing::One),
        Self::SymbolGridSpacing(SymbolGridSpacing::Two),
        Self::SymbolGridSpacing(SymbolGridSpacing::Five),
        Self::SymbolGridSpacing(SymbolGridSpacing::Ten),
        Self::EditSymbolInPlace,
        Self::ExitSymbolInPlace,
    ];

    /// The key a shortcut profile names this command by.
    pub const fn key(self) -> CommandKey {
        match self {
            Self::NewStimulusDefinition => CommandKey::new("stimulus-new"),
            Self::DuplicateStimulusDefinition => CommandKey::new("stimulus-duplicate"),
            Self::DeleteStimulusDefinition => CommandKey::new("stimulus-delete"),
            Self::PlaceSourceFromDefinition => CommandKey::new("stimulus-place"),
            Self::UseStimulusOnSource => CommandKey::new("stimulus-use"),
            Self::OpenSourceStimulus => CommandKey::new("stimulus-open-in-library"),
            Self::MakeSourceLocalCopy => CommandKey::new("stimulus-make-local-copy"),
            Self::SaveSourceAsStimulus => CommandKey::new("stimulus-save-from-source"),
            Self::ImportStimuli => CommandKey::new("stimulus-import"),
            Self::ExportStimuli => CommandKey::new("stimulus-export"),
            Self::CopyStimuliFromProject => CommandKey::new("stimulus-copy-from-project"),
            Self::GridSnapRouting => CommandKey::new("grid-snap-routing"),
            Self::VisibilityOptions => CommandKey::new("visibility-options"),
            Self::SelectionBulkEdit => CommandKey::new("design-bulk-tools"),
            Self::RuleSetup => CommandKey::new("design-rule-setup"),
            Self::RenameSelection => CommandKey::new("rename-selection"),
            Self::CellParameters => CommandKey::new("cell-parameters"),
            Self::RenumberParts => CommandKey::new("renumber-parts"),
            Self::CleanUpSchematic => CommandKey::new("clean-up-schematic"),
            Self::ReplaceInstance => CommandKey::new("replace-instance"),
            Self::CreateHierarchy => CommandKey::new("create-hierarchy"),
            Self::SymbolForSubcircuit => CommandKey::new("symbol-for-subcircuit"),
            Self::ImportLtspiceSymbol => CommandKey::new("import-ltspice-symbol"),
            Self::FindReplace => CommandKey::new("find-replace"),
            Self::FindNext => CommandKey::new("find-next"),
            Self::FindPrevious => CommandKey::new("find-previous"),
            Self::PlaceInstance => CommandKey::new("place-instance"),
            Self::PlaceWire => CommandKey::new("place-wire"),
            Self::PlaceBus => CommandKey::new("place-bus"),
            Self::PlaceBusTap => CommandKey::new("place-bus-tap"),
            Self::PlaceJunction => CommandKey::new("place-junction"),
            Self::PlaceNoConnect => CommandKey::new("place-no-connect"),
            Self::PlaceLabel => CommandKey::new("place-label"),
            Self::PlaceOffSheetConnector => CommandKey::new("place-off-sheet-connector"),
            Self::PlaceProbe => CommandKey::new("place-probe"),
            Self::PlacePin => CommandKey::new("place-pin"),
            Self::PlaceText => CommandKey::new("place-text"),
            Self::PlaceSpiceDirective => CommandKey::new("place-spice-directive"),
            Self::PlaceRectangle => CommandKey::new("place-rectangle"),
            Self::PlaceLine => CommandKey::new("place-line"),
            Self::PlacePolygon => CommandKey::new("place-polygon"),
            Self::PlaceArc => CommandKey::new("place-arc"),
            Self::PlaceResistor => CommandKey::new("place-resistor"),
            Self::PlaceCapacitor => CommandKey::new("place-capacitor"),
            Self::PlaceInductor => CommandKey::new("place-inductor"),
            Self::PlaceDiode => CommandKey::new("place-diode"),
            Self::PlaceGround => CommandKey::new("place-ground"),
            Self::PlaceVoltageSource => CommandKey::new("place-voltage-source"),
            Self::PlaceCurrentSource => CommandKey::new("place-current-source"),
            Self::SelectTool => CommandKey::new("select-tool"),
            Self::FitSchematicContent => CommandKey::new("canvas-fit-content"),
            Self::CycleGrid => CommandKey::new("cycle-grid"),
            Self::GridDots => CommandKey::new("grid-dots"),
            Self::GridLines => CommandKey::new("grid-lines"),
            Self::GridOff => CommandKey::new("grid-off"),
            Self::AscendHierarchy => CommandKey::new("ascend-hierarchy"),
            Self::DescendHierarchy => CommandKey::new("descend-hierarchy"),
            Self::DescendHierarchyDirect => CommandKey::new("descend-selected-instance"),
            Self::ClearChecks => CommandKey::new("clear-checks"),
            Self::NextViolation => CommandKey::new("next-violation"),
            Self::PreviousViolation => CommandKey::new("previous-violation"),
            Self::AnnotateOperatingPoint => CommandKey::new("annotate-operating-point"),
            Self::AnnotateTransientVoltages => CommandKey::new("annotate-transient-voltages"),
            Self::CheckCellview => CommandKey::new("check-cellview"),
            Self::CheckDesign => CommandKey::new("check-design"),
            Self::RotateSelection => CommandKey::new("rotate-selection"),
            Self::RotateSelectionCounterClockwise => CommandKey::new("rotate-selection-ccw"),
            Self::MirrorSelectionHorizontal => CommandKey::new("mirror-selection-horizontal"),
            Self::MirrorSelectionVertical => CommandKey::new("mirror-selection-vertical"),
            Self::AlignSelectionLeft => CommandKey::new("align-selection-left"),
            Self::AlignSelectionCenter => CommandKey::new("align-selection-horizontal-centers"),
            Self::AlignSelectionRight => CommandKey::new("align-selection-right"),
            Self::AlignSelectionTop => CommandKey::new("align-selection-top"),
            Self::AlignSelectionMiddle => CommandKey::new("align-selection-vertical-centers"),
            Self::AlignSelectionBottom => CommandKey::new("align-selection-bottom"),
            Self::DistributeSelectionHorizontal => {
                CommandKey::new("distribute-selection-horizontal")
            }
            Self::DistributeSelectionVertical => CommandKey::new("distribute-selection-vertical"),
            Self::SnapSelectionToGrid => CommandKey::new("snap-selection-to-grid"),
            Self::ResetLabelPosition => CommandKey::new("reset-label-position"),
            Self::SnapToStandardValue => CommandKey::new("snap-to-standard-value"),
            Self::SetStandardValueSeries(ESeries::E6) => CommandKey::new("standard-values-e6"),
            Self::SetStandardValueSeries(ESeries::E12) => CommandKey::new("standard-values-e12"),
            Self::SetStandardValueSeries(ESeries::E24) => CommandKey::new("standard-values-e24"),
            Self::SetStandardValueSeries(ESeries::E48) => CommandKey::new("standard-values-e48"),
            Self::SetStandardValueSeries(ESeries::E96) => CommandKey::new("standard-values-e96"),
            Self::SetStandardValueSeries(ESeries::E192) => CommandKey::new("standard-values-e192"),
            Self::AlignMatchingPins => CommandKey::new("align-matching-pins"),
            Self::ArrangeNetLabels => CommandKey::new("arrange-net-labels"),
            Self::JoinCollinearWires => CommandKey::new("join-collinear-wires"),
            Self::SelectOfKind(SchematicObjectKind::Instances) => {
                CommandKey::new("select-instances")
            }
            Self::SelectOfKind(SchematicObjectKind::Wires) => CommandKey::new("select-wires"),
            Self::SelectOfKind(SchematicObjectKind::NetLabels) => {
                CommandKey::new("select-net-labels")
            }
            Self::SelectOfKind(SchematicObjectKind::Pins) => CommandKey::new("select-pins"),
            Self::SelectOfKind(SchematicObjectKind::Text) => CommandKey::new("select-text"),
            Self::SelectOfKind(SchematicObjectKind::Shapes) => CommandKey::new("select-shapes"),
            Self::SelectionFilter(SelectionFilterKind::PartsAndPins) => {
                CommandKey::new("selection-filter-parts")
            }
            Self::SelectionFilter(SelectionFilterKind::WiresAndBuses) => {
                CommandKey::new("selection-filter-wires")
            }
            Self::SelectionFilter(SelectionFilterKind::NetLabels) => {
                CommandKey::new("selection-filter-labels")
            }
            Self::SelectionFilter(SelectionFilterKind::NotesShapesAndProbes) => {
                CommandKey::new("selection-filter-annotations")
            }
            Self::SelectSame(SameCriterion::Cell) => CommandKey::new("select-same-cell"),
            Self::SelectSame(SameCriterion::Value) => CommandKey::new("select-same-value"),
            Self::SelectSame(SameCriterion::Model) => CommandKey::new("select-same-model"),
            Self::SelectSame(SameCriterion::Name) => CommandKey::new("select-same-name"),
            Self::SelectSame(SameCriterion::Net) => CommandKey::new("select-same-net"),
            Self::SelectSame(SameCriterion::Kind) => CommandKey::new("select-same-kind"),
            Self::FindSameInDesign => CommandKey::new("find-same-in-design"),
            Self::ObjectProperties => CommandKey::new("object-properties"),
            Self::MoveSelection => CommandKey::new("move-selection"),
            Self::StretchSelection => CommandKey::new("stretch-selection"),
            Self::ArraySelection => CommandKey::new("array-selection"),
            Self::SwapToRSpiceSymbols => CommandKey::new("swap-to-rspice-symbols"),
            Self::UpdateInstanceInterface => CommandKey::new("update-instance-interface"),
            Self::UpdateAllInstanceInterfaces => CommandKey::new("update-all-instances"),
            Self::HighlightNet => CommandKey::new("highlight-net"),
            Self::SymbolPinTool => CommandKey::new("symbol-pin-tool"),
            Self::SymbolPolylineTool => CommandKey::new("symbol-line-tool"),
            Self::SymbolRectangleTool => CommandKey::new("symbol-rectangle-tool"),
            Self::SymbolCircleTool => CommandKey::new("symbol-circle-tool"),
            Self::SymbolArcTool => CommandKey::new("symbol-arc-tool"),
            Self::SymbolPolygonTool => CommandKey::new("symbol-polygon-tool"),
            Self::SymbolTextTool => CommandKey::new("symbol-text-tool"),
            Self::SymbolUpdatePinsFromContract => CommandKey::new("update-pins-from-contract"),
            Self::SymbolCreateSchematicPins => CommandKey::new("create-schematic-pins-from-symbol"),
            Self::SymbolSnapToGrid => CommandKey::new("symbol-snap-to-grid"),
            Self::SymbolGridSpacing(SymbolGridSpacing::One) => {
                CommandKey::new("symbol-grid-spacing-1")
            }
            Self::SymbolGridSpacing(SymbolGridSpacing::Two) => {
                CommandKey::new("symbol-grid-spacing-2")
            }
            Self::SymbolGridSpacing(SymbolGridSpacing::Five) => {
                CommandKey::new("symbol-grid-spacing-5")
            }
            Self::SymbolGridSpacing(SymbolGridSpacing::Ten) => {
                CommandKey::new("symbol-grid-spacing-10")
            }
            Self::EditSymbolInPlace => CommandKey::new("edit-symbol-in-place"),
            Self::ExitSymbolInPlace => CommandKey::new("exit-symbol-in-place"),
        }
    }

    /// The documentation shape the command arms, if it arms one.
    pub const fn documentation_shape(self) -> Option<crate::state::DocumentationShapeKind> {
        use crate::state::DocumentationShapeKind as Kind;
        match self {
            Self::PlaceRectangle => Some(Kind::Rectangle),
            Self::PlaceLine => Some(Kind::Line),
            Self::PlacePolygon => Some(Kind::Polygon),
            Self::PlaceArc => Some(Kind::Arc),
            _ => None,
        }
    }

    /// Whether the command arms a placement on the schematic.
    pub(crate) const fn places(self) -> bool {
        matches!(
            self,
            Self::PlaceInstance
                | Self::PlaceWire
                | Self::PlaceBus
                | Self::PlaceBusTap
                | Self::PlaceJunction
                | Self::PlaceNoConnect
                | Self::PlaceLabel
                | Self::PlaceOffSheetConnector
                | Self::PlaceProbe
                | Self::PlacePin
                | Self::PlaceText
                | Self::PlaceSpiceDirective
                | Self::PlaceRectangle
                | Self::PlaceLine
                | Self::PlacePolygon
                | Self::PlaceArc
                | Self::PlaceResistor
                | Self::PlaceCapacitor
                | Self::PlaceInductor
                | Self::PlaceDiode
                | Self::PlaceGround
                | Self::PlaceVoltageSource
                | Self::PlaceCurrentSource
        )
    }

    /// The command a shortcut profile names by `key`, if the feature
    /// declares it.
    pub fn from_key(key: CommandKey) -> Option<Self> {
        Self::ALL.into_iter().find(|command| command.key() == key)
    }

    /// What the command declares about itself. Every Stimulus Library verb
    /// needs an open project and keeps the global shortcut context, since
    /// each opens the library wherever it is asked for; the verbs on the
    /// selected sources are chords of the design workspace, where the
    /// sources are drawn. The project dialogs also wait for a
    /// project operation, and every schematic dialog is a chord of the design
    /// workspace. Rename, Replace instance and Create
    /// hierarchy edit the drawing, so each commits the inspector's pending
    /// edit and is refused on a read-only schematic. A symbol from a model or
    /// subcircuit is made in the project's library and placed on the drawing,
    /// so it also commits that edit. Find and replace only
    /// brings Find forward with its Replace row, which says itself why a
    /// read-only view cannot change; it needs an open project and waits for
    /// a project operation. Rename and Find and replace have chords.
    /// Every placement but the probe edits the drawing and is one Repeat
    /// last command runs again. The select tool, the grid and Fit content
    /// change only what the canvas shows, so none needs a project.
    /// Moving up or down the hierarchy commits the inspector's pending edit
    /// and is a chord of the design workspace; the direct descent needs an
    /// open project and stays out of the palette. The finding tour keeps
    /// the violation-navigation context, and clearing the checks and the
    /// annotation switches the global one. Both design checks commit the
    /// inspector's pending edit and are chords of the design workspace;
    /// checking the whole design also needs an open project.
    /// Every turn, flip, layout and snap, and the collinear join, edits the
    /// drawing and is one Repeat last command runs again; the turns and
    /// flips have chords of every drawing canvas, symbols included, and the
    /// snaps are chords of the schematic canvas.
    /// Choosing the standard-value series needs an open project and is a
    /// chord of the design workspace.
    /// Selecting by kind and Properties are chords of the edit context, and
    /// Highlight net of the design workspace. Move, Stretch, Create array,
    /// the symbol swap and the interface updates edit the drawing and are
    /// chords of the canvas; Move and Stretch have chords and are ones Repeat
    /// last command runs again.
    /// The symbol editor's commands change only the symbol canvas's own
    /// state or its document, or, creating schematic pins, the schematic
    /// beside it, and are chords of the symbol canvas, the tools
    /// with chords of their own; editing a symbol in place is a chord of the
    /// design workspace, and Return leaves it. Cycling the grid is a chord
    /// of every drawing canvas.
    pub const fn declared_spec(self) -> CommandSpec {
        let palette = CommandFlags::PALETTE_VISIBLE;
        let open = palette.with(CommandFlags::REQUIRES_OPEN_PROJECT, true);
        let project = open.with(CommandFlags::BLOCKED_BY_PROJECT_OPERATION, true);
        let global = ShortcutContext::Global;
        let design = ShortcutContext::DesignWorkspace;
        let edits = palette
            .with(CommandFlags::EDITS_ACTIVE_DOCUMENT, true)
            .with(CommandFlags::COMMITS_INSPECTOR_EDIT, true);
        let project_edits = project
            .with(CommandFlags::EDITS_ACTIVE_DOCUMENT, true)
            .with(CommandFlags::COMMITS_INSPECTOR_EDIT, true);
        let edit = ShortcutContext::EditContext;
        let canvas = ShortcutContext::EngineeringCanvas;
        let drawing = ShortcutContext::DrawingCanvas;
        let place = edits.with(CommandFlags::REPEATABLE, true);
        let commits = palette.with(CommandFlags::COMMITS_INSPECTOR_EDIT, true);
        let direct = CommandFlags::NONE
            .with(CommandFlags::REQUIRES_OPEN_PROJECT, true)
            .with(CommandFlags::COMMITS_INSPECTOR_EDIT, true);
        let violations = ShortcutContext::ViolationNavigation;
        let symbol_canvas = ShortcutContext::SymbolCanvas;
        let checks_project = open.with(CommandFlags::COMMITS_INSPECTOR_EDIT, true);
        let arrange = edits.with(CommandFlags::REPEATABLE, true);
        let (label, group, flags, context, bindings) = match self {
            Self::NewStimulusDefinition => ("New stimulus", STIMULUS, open, global, NONE),
            Self::DuplicateStimulusDefinition => {
                ("Duplicate stimulus", STIMULUS, open, global, NONE)
            }
            Self::DeleteStimulusDefinition => ("Delete stimulus", STIMULUS, open, global, NONE),
            Self::PlaceSourceFromDefinition => (
                "Place a source that follows the stimulus",
                STIMULUS,
                open,
                global,
                NONE,
            ),
            Self::UseStimulusOnSource => ("Use stimulus\u{2026}", STIMULUS, edits, design, NONE),
            Self::OpenSourceStimulus => ("Open in Stimulus Library", STIMULUS, open, design, NONE),
            Self::MakeSourceLocalCopy => ("Make local copy", STIMULUS, edits, design, NONE),
            Self::SaveSourceAsStimulus => {
                ("Save as stimulus\u{2026}", STIMULUS, edits, design, NONE)
            }
            Self::ImportStimuli => ("Import stimuli\u{2026}", STIMULUS, open, global, NONE),
            Self::ExportStimuli => ("Export stimuli\u{2026}", STIMULUS, open, global, NONE),
            Self::CopyStimuliFromProject => (
                "Copy stimuli from another project\u{2026}",
                STIMULUS,
                open,
                global,
                NONE,
            ),
            Self::GridSnapRouting => (
                "Grid, snap and wire routing\u{2026}",
                "View",
                palette,
                design,
                NONE,
            ),
            Self::VisibilityOptions => ("Display options\u{2026}", "View", palette, design, NONE),
            Self::SelectionBulkEdit => ("Bulk edit\u{2026}", "Edit", project, design, NONE),
            Self::RuleSetup => ("Design rule setup\u{2026}", "Design", project, design, NONE),
            Self::RenameSelection => ("Rename…", "Edit", edits, edit, RENAME_SELECTION),
            Self::CellParameters => (
                "Cell parameters\u{2026}",
                "Design",
                project_edits,
                design,
                NONE,
            ),
            Self::CleanUpSchematic => (
                "Clean up schematic\u{2026}",
                "Design",
                project_edits,
                design,
                NONE,
            ),
            Self::RenumberParts => (
                "Renumber parts\u{2026}",
                "Design",
                project_edits,
                design,
                NONE,
            ),
            Self::ReplaceInstance => ("Replace instance\u{2026}", "Edit", edits, canvas, NONE),
            Self::CreateHierarchy => (
                "Create hierarchy\u{2026}",
                "Design",
                project_edits,
                canvas,
                NONE,
            ),
            Self::SymbolForSubcircuit => (
                "Symbol for subcircuit\u{2026}",
                "Design",
                project.with(CommandFlags::COMMITS_INSPECTOR_EDIT, true),
                design,
                NONE,
            ),
            Self::ImportLtspiceSymbol => (
                "Import LTspice symbol\u{2026}",
                "File",
                project,
                global,
                NONE,
            ),
            Self::FindReplace => (
                "Find and replace\u{2026}",
                "Edit",
                project,
                canvas,
                FIND_REPLACE,
            ),
            Self::FindNext => ("Find next", "Edit", project, canvas, FIND_NEXT),
            Self::FindPrevious => ("Find previous", "Edit", project, canvas, FIND_PREVIOUS),
            Self::PlaceInstance => ("Place instance…", "Design", place, canvas, PLACE_INSTANCE),
            Self::PlaceWire => ("Draw wire", "Design", place, canvas, PLACE_WIRE),
            Self::PlaceBus => ("Draw bus", "Design", place, canvas, PLACE_BUS),
            Self::PlaceBusTap => ("Place bus tap", "Design", place, canvas, PLACE_BUS_TAP),
            Self::PlaceJunction => ("Place junction", "Design", place, canvas, PLACE_JUNCTION),
            Self::PlaceNoConnect => (
                "Place no-connect",
                "Design",
                place,
                canvas,
                PLACE_NO_CONNECT,
            ),
            Self::PlaceLabel => ("Place net label", "Design", place, canvas, PLACE_LABEL),
            // Every plausible mnemonic in the placement family is taken; the
            // toolbar and the palette are its routes.
            Self::PlaceOffSheetConnector => ("Off-sheet connector", "Design", place, canvas, NONE),
            Self::PlaceProbe => ("Probe", "Design", palette, canvas, PLACE_PROBE),
            Self::PlacePin => ("Create pins\u{2026}", "Design", place, canvas, PLACE_PIN),
            Self::PlaceText => (
                "Place text or note\u{2026}",
                "Design",
                place,
                canvas,
                PLACE_TEXT,
            ),
            Self::PlaceSpiceDirective => (
                "Place SPICE directive\u{2026}",
                "Design",
                place,
                canvas,
                PLACE_SPICE_DIRECTIVE,
            ),
            // Each shape is a tool of its own, drawn by a drag, as KiCad's and
            // Altium's are; none takes a key by default.
            Self::PlaceRectangle => ("Draw rectangle", "Design", place, canvas, NONE),
            Self::PlaceLine => ("Draw line", "Design", place, canvas, NONE),
            Self::PlacePolygon => ("Draw polygon", "Design", place, canvas, NONE),
            Self::PlaceArc => ("Draw arc", "Design", place, canvas, NONE),
            Self::PlaceResistor => ("Place resistor", "Design", place, canvas, PLACE_RESISTOR),
            Self::PlaceCapacitor => ("Place capacitor", "Design", place, canvas, PLACE_CAPACITOR),
            Self::PlaceInductor => ("Place inductor", "Design", place, canvas, PLACE_INDUCTOR),
            Self::PlaceDiode => ("Place diode", "Design", place, canvas, PLACE_DIODE),
            Self::PlaceGround => ("Place ground", "Design", place, canvas, PLACE_GROUND),
            Self::PlaceVoltageSource => (
                "Place voltage source",
                "Design",
                place,
                canvas,
                PLACE_VOLTAGE_SOURCE,
            ),
            Self::PlaceCurrentSource => (
                "Place current source",
                "Design",
                place,
                canvas,
                PLACE_CURRENT_SOURCE,
            ),
            Self::SelectTool => ("Select tool", "Design", palette, edit, NONE),
            Self::FitSchematicContent => {
                ("Fit content", "View", palette, edit, FIT_SCHEMATIC_CONTENT)
            }
            Self::CycleGrid => ("Cycle grid display", "View", palette, edit, CYCLE_GRID),
            Self::GridDots => ("Dot grid", "View", palette, canvas, NONE),
            Self::GridLines => ("Line grid", "View", palette, canvas, NONE),
            Self::GridOff => ("No grid", "View", palette, canvas, NONE),
            Self::AscendHierarchy => (
                "Return to parent",
                "Design",
                commits,
                design,
                ASCEND_HIERARCHY,
            ),
            // Two gestures, two rows: this one opens the descend dialog, and
            // the direct gesture below goes straight to the master. Sharing one
            // title made them indistinguishable everywhere the palette, the
            // shortcut editor and the command reference list them side by side.
            Self::DescendHierarchy => (
                "Descend with options\u{2026}",
                "Design",
                commits,
                design,
                DESCEND_HIERARCHY,
            ),
            Self::DescendHierarchyDirect => (
                "Descend",
                "Design",
                direct,
                design,
                DESCEND_HIERARCHY_DIRECT,
            ),
            Self::ClearChecks => ("Clear check results", "Design", palette, global, NONE),
            Self::NextViolation => (
                "Next violation",
                "Design",
                palette,
                violations,
                NEXT_VIOLATION,
            ),
            Self::PreviousViolation => (
                "Previous violation",
                "Design",
                palette,
                violations,
                PREVIOUS_VIOLATION,
            ),
            Self::AnnotateOperatingPoint => (
                "Annotate DC operating point",
                "Simulate",
                palette,
                global,
                NONE,
            ),
            Self::AnnotateTransientVoltages => (
                "Annotate transient voltages",
                "Simulate",
                palette,
                global,
                NONE,
            ),
            Self::CheckCellview => ("Check cellview", "Design", commits, design, CHECK_CELLVIEW),
            // Ctrl+Alt+E is AltGr+E, the euro sign, on most European
            // layouts, and every other chord of the check family is taken;
            // the Design menu, the toolbar and the palette are its routes.
            Self::CheckDesign => ("Check design", "Design", checks_project, design, NONE),
            Self::RotateSelection => (
                "Rotate clockwise",
                "Design",
                arrange,
                edit,
                ROTATE_SELECTION,
            ),
            Self::RotateSelectionCounterClockwise => (
                "Rotate counter-clockwise",
                "Design",
                arrange,
                edit,
                ROTATE_SELECTION_CCW,
            ),
            Self::MirrorSelectionHorizontal => (
                "Mirror about vertical axis",
                "Design",
                arrange,
                edit,
                MIRROR_SELECTION_HORIZONTAL,
            ),
            Self::MirrorSelectionVertical => (
                "Mirror about horizontal axis",
                "Design",
                arrange,
                edit,
                MIRROR_SELECTION_VERTICAL,
            ),
            Self::AlignSelectionLeft => ("Align left", "Design", arrange, global, NONE),
            Self::AlignSelectionCenter => {
                ("Align horizontal centers", "Design", arrange, global, NONE)
            }
            Self::AlignSelectionRight => ("Align right", "Design", arrange, global, NONE),
            Self::AlignSelectionTop => ("Align top", "Design", arrange, global, NONE),
            Self::AlignSelectionMiddle => {
                ("Align vertical centers", "Design", arrange, global, NONE)
            }
            Self::AlignSelectionBottom => ("Align bottom", "Design", arrange, global, NONE),
            Self::DistributeSelectionHorizontal => {
                ("Distribute horizontally", "Design", arrange, global, NONE)
            }
            Self::DistributeSelectionVertical => {
                ("Distribute vertically", "Design", arrange, global, NONE)
            }
            Self::SnapSelectionToGrid => {
                ("Snap selection to grid", "Design", arrange, canvas, NONE)
            }
            Self::ResetLabelPosition => ("Reset label position", "Design", arrange, canvas, NONE),
            Self::SnapToStandardValue => {
                ("Snap to standard value", "Design", arrange, canvas, NONE)
            }
            Self::SetStandardValueSeries(series) => {
                let label = match series {
                    ESeries::E6 => "E6 standard values",
                    ESeries::E12 => "E12 standard values",
                    ESeries::E24 => "E24 standard values",
                    ESeries::E48 => "E48 standard values",
                    ESeries::E96 => "E96 standard values",
                    ESeries::E192 => "E192 standard values",
                };
                (label, "Design", open, design, NONE)
            }
            Self::AlignMatchingPins => ("Align matching pins", "Design", arrange, global, NONE),
            Self::ArrangeNetLabels => ("Arrange net labels", "Design", arrange, global, NONE),
            Self::JoinCollinearWires => ("Join collinear wires", "Design", arrange, global, NONE),
            Self::SelectOfKind(kind) => {
                let label = match kind {
                    SchematicObjectKind::Instances => "Select instances",
                    SchematicObjectKind::Wires => "Select wires",
                    SchematicObjectKind::NetLabels => "Select net labels",
                    SchematicObjectKind::Pins => "Select pins",
                    SchematicObjectKind::Text => "Select text",
                    SchematicObjectKind::Shapes => "Select shapes",
                };
                (label, "Edit", palette, edit, NONE)
            }
            Self::SelectionFilter(kind) => {
                let label = match kind {
                    SelectionFilterKind::PartsAndPins => "Selection filter: parts and pins",
                    SelectionFilterKind::WiresAndBuses => "Selection filter: wires and buses",
                    SelectionFilterKind::NetLabels => "Selection filter: net labels",
                    SelectionFilterKind::NotesShapesAndProbes => {
                        "Selection filter: notes, shapes and probes"
                    }
                };
                (label, "Edit", palette, edit, NONE)
            }
            // A selection, not an edit, and one "." runs again against the
            // object clicked or pointed at next.
            Self::SelectSame(criterion) => {
                let label = match criterion {
                    SameCriterion::Cell => "Select same cell",
                    SameCriterion::Value => "Select same value",
                    SameCriterion::Model => "Select same model",
                    SameCriterion::Name => "Select same name",
                    SameCriterion::Net => "Select same net",
                    SameCriterion::Kind => "Select same kind",
                };
                let repeats = palette.with(CommandFlags::REPEATABLE, true);
                (label, "Edit", repeats, canvas, NONE)
            }
            Self::FindSameInDesign => ("Find same in design", "Edit", palette, canvas, NONE),
            Self::ObjectProperties => (
                "Properties\u{2026}",
                "Edit",
                palette,
                edit,
                OBJECT_PROPERTIES,
            ),
            Self::MoveSelection => ("Move", "Edit", place, drawing, MOVE_SELECTION),
            Self::StretchSelection => ("Stretch", "Edit", place, drawing, STRETCH_SELECTION),
            Self::ArraySelection => ("Create array\u{2026}", "Edit", edits, canvas, NONE),
            Self::SwapToRSpiceSymbols => ("Swap to RSpice symbols", "Edit", edits, canvas, NONE),
            Self::UpdateInstanceInterface => {
                ("Update instance interface", "Design", edits, canvas, NONE)
            }
            Self::UpdateAllInstanceInterfaces => {
                ("Update all instances", "Design", edits, canvas, NONE)
            }
            Self::HighlightNet => ("Highlight net", "Design", palette, canvas, HIGHLIGHT_NET),
            Self::SymbolPinTool => (
                "Place symbol pin",
                "Design",
                palette,
                symbol_canvas,
                SYMBOL_PIN,
            ),
            Self::SymbolPolylineTool => (
                "Draw symbol line",
                "Design",
                palette,
                symbol_canvas,
                SYMBOL_POLYLINE,
            ),
            Self::SymbolRectangleTool => (
                "Draw symbol rectangle",
                "Design",
                palette,
                symbol_canvas,
                SYMBOL_RECTANGLE,
            ),
            Self::SymbolCircleTool => (
                "Draw symbol circle",
                "Design",
                palette,
                symbol_canvas,
                SYMBOL_CIRCLE,
            ),
            Self::SymbolArcTool => (
                "Draw symbol arc",
                "Design",
                palette,
                symbol_canvas,
                SYMBOL_ARC,
            ),
            Self::SymbolPolygonTool => (
                "Draw symbol polygon",
                "Design",
                palette,
                symbol_canvas,
                SYMBOL_POLYGON,
            ),
            Self::SymbolTextTool => (
                "Place symbol text",
                "Design",
                palette,
                symbol_canvas,
                SYMBOL_TEXT,
            ),
            // Where a symbol is in front the command is named for the drawing
            // it takes the pins from (`update_pins_label`); this is its name
            // with none.
            Self::SymbolUpdatePinsFromContract => (
                "Update pins from schematic",
                "Design",
                palette,
                symbol_canvas,
                NONE,
            ),
            Self::SymbolCreateSchematicPins => (
                "Create schematic pins from symbol",
                "Design",
                palette,
                symbol_canvas,
                NONE,
            ),
            Self::SymbolSnapToGrid => ("Snap to grid", "View", palette, symbol_canvas, NONE),
            Self::SymbolGridSpacing(spacing) => {
                let label = match spacing {
                    SymbolGridSpacing::One => "Symbol grid 0.25 mm",
                    SymbolGridSpacing::Two => "Symbol grid 0.5 mm",
                    SymbolGridSpacing::Five => "Symbol grid 1.25 mm",
                    SymbolGridSpacing::Ten => "Symbol grid 2.5 mm",
                };
                (label, "View", palette, symbol_canvas, NONE)
            }
            Self::EditSymbolInPlace => (
                "Edit symbol in place",
                "Design",
                palette,
                design,
                EDIT_SYMBOL_IN_PLACE,
            ),
            Self::ExitSymbolInPlace => (
                "Return to parent schematic",
                "Design",
                palette,
                symbol_canvas,
                EXIT_SYMBOL_IN_PLACE,
            ),
        };
        CommandSpec {
            key: self.key(),
            label,
            group,
            flags,
            context,
            bindings,
            owner: CommandOwner::Design,
        }
    }
}

/// What Update pins is called where the symbol's interface is read from
/// `source`, as `Model::symbol_contract_source` names it: the drawing the
/// pins come from, "Update pins from module" for a cell a compiled module
/// defines, "... from model" for a symbol bound to a model, and "... from
/// schematic" otherwise. The menu row, the palette, the toolbar and the
/// undo step all read this one name.
pub fn update_pins_label(source: &str) -> &'static str {
    match source {
        "module" => "Update pins from module",
        "model" => "Update pins from model",
        _ => "Update pins from schematic",
    }
}
