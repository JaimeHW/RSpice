//! The commands the source feature declares, as the registry lists them:
//! opening, importing, exporting and generating a netlist, importing an
//! LTspice or QSPICE schematic, a new Verilog-A device, where an instance sits in the generated deck, the Code
//! workspace's find, its run deck and document tools, the source editor's
//! line, navigation, finding and folding commands, building the generated
//! deck again and comparing its revisions, the Verilog-A compiler, its build settings and the
//! symbol of the module it compiles.
//!
//! What each command does is the feature's own; what it declares here is all
//! the shell's order, menus, palette and shortcut profile read of it.

use egui::Key;

use crate::state::command_catalog::{
    CommandKey, CommandPlatform, ShortcutBinding, ShortcutChord, ShortcutContext, ShortcutKind,
};
use crate::state::{CellViewRef, LibraryCellInstance};
use crate::workbench::framework::command_registry::{CommandFlags, CommandOwner, CommandSpec, ids};
use crate::workbench::framework::requests::{
    Drain, EditorViewCommand, Request, SourceEditorRequest, StandardCommand, StructuralCommand,
};

/// One command of the source feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceCommand {
    /// A cell whose Verilog-A module the reader writes next, with the symbol
    /// its ports generate.
    NewVerilogADevice,
    /// Open deck…: a SPICE file, as one of the project's decks.
    OpenNetlist,
    /// New deck: a new deck of the project, a file on the desktop and text
    /// the project keeps where there is no file system.
    NewDeck,
    /// Save deck as…: the open deck written to a new file, which the
    /// project reads it from from then on.
    SaveDeckAs,
    /// New deck from netlist…: the generated netlist written to a new deck
    /// file and opened as a deck of the project; nothing links it back.
    SaveNetlistAsDeck,
    ImportVerilogA,
    ImportLtspiceSchematic,
    ImportQspiceSchematic,
    ImportKicadSchematic,
    ExportNetlist,
    /// Export deck…: the deck the project keeps as text, alone, as a file.
    ExportDeck,
    /// Export deck and files (ZIP)…: the deck the project keeps as text and
    /// the files kept with it, as one ZIP.
    ExportDeckFiles,
    GenerateNetlist,
    /// Sole owner of "locate this instance in the generated deck". The
    /// canvas context menu, the instance inspector and the design navigator
    /// all route here rather than each moving the workspace themselves.
    ShowInNetlist,
    /// The way back: the instance or net the generated netlist's line under
    /// the caret was written for, selected on its schematic.
    ShowInSchematic,
    /// The voltage of the node under the caret, from the run of the deck or
    /// netlist in front, added to the waveform viewer's plot.
    PlotNodeVoltage,
    /// The current of the device under the caret, likewise.
    PlotDeviceCurrent,
    /// Open the find bar of the source editor in front.
    FindCodeDocument,
    /// Open the find bar with its replace row, where the text may change.
    ReplaceInCodeDocument,
    /// The next match of the source editor's last search, from the caret,
    /// with its find bar open or closed.
    FindNextInCode,
    /// The match before the caret, likewise.
    FindPreviousInCode,
    /// The deck Run runs on the Netlist workspace, brought to the front.
    ShowRunDeck,
    /// Include folders: the folders the project's decks search for the
    /// files they include.
    ManageSourceDocument,
    /// The source editor's line, navigation and folding commands. Each acts
    /// on the source editor the page on screen shows as its document, and
    /// only there.
    ToggleLineComment,
    /// Wrap the selection in a block comment or take it away, in a
    /// language that writes them.
    ToggleBlockComment,
    IndentLines,
    OutdentLines,
    DuplicateLine,
    DeleteLine,
    MoveLineUp,
    MoveLineDown,
    GoToMatchingBracket,
    GoToLine,
    /// The next or previous finding in the focused source document.
    NextProblem,
    PreviousProblem,
    /// Say what the finding at the caret of the focused source document is.
    ShowProblemAtCaret,
    /// What a hover over the name or expression at the caret of the deck in
    /// front says, shown at the caret: the keyboard's way to a value.
    ShowValueAtCaret,
    FormatDocument,
    FoldSelection,
    UnfoldAtCaret,
    FoldAll,
    UnfoldAll,
    /// Wrap the lines too long for the view in every source editor, or let
    /// them run on.
    ToggleWordWrap,
    /// Language navigation from the caret of the active source editor, for
    /// languages whose language service answers it.
    GoToDefinition,
    FindReferences,
    RenameSymbol,
    /// The signature of the directive or call at the caret of the netlist in
    /// front, shown at the caret.
    SignatureHelp,
    /// Find a name or a line in every file of the deck: the navigator's
    /// search, with the keyboard in it.
    WorkspaceSymbols,
    /// Apply the fix the check offers first for the finding at the caret of
    /// the deck in front.
    ApplyQuickFix,
    /// Build the generated netlist again from its files as they are now.
    RebuildNetlist,
    CompareGeneratedRevisions,
    CompileVerilogA,
    CancelVerilogACompile,
    VerilogABuildSettings,
    VerilogAOpenSymbol,
    /// Place the Verilog-A device in front in the schematic it is offered
    /// to.
    VerilogAPlace,
}

/// A dropped file ready to dispatch. Desktop files stay on disk until the
/// receiving workflow opens them. Browsers hand over a name and the result
/// of an asynchronous read, with no native path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DroppedFile {
    pub path: Option<std::path::PathBuf>,
    pub name: String,
    pub bytes: Option<std::sync::Arc<[u8]>>,
}

/// What the source feature hands the shell, which carries it out over the
/// whole application as the shell's table once did in place: opening and
/// importing a netlist or a Verilog-A file through the file workflow,
/// importing an LTspice or QSPICE schematic, exporting the deck from outside
/// the netlist page, the generated deck, the
/// selected instance's line in it, the source editor's
/// find and document tools, language navigation from
/// the caret, the Verilog-A compile, its build settings and the symbol of
/// the module it compiles; and, from the feature's dialogs, creating the
/// device New Verilog-A device drafted, importing the cells Import
/// Verilog-A planned, replacing the source Replace source from file
/// confirmed, saving Build settings, then compiling when the reader asked
/// for both, replacing every match Find in source found, the source
/// document dialogs' choices that write the project's sources, and the
/// rename Rename symbol confirmed; and, from its navigators, the library
/// section a Netlist outline row chose, picking an include's file again,
/// a source rail's file action and opening a placed instance of the
/// Verilog-A cell; and, from the netlist page's dialogs, the revision
/// comparison and a find window press; and, from the netlist page itself,
/// saving the file in front, the quick fix,
/// formatting and a dropped file.
/// Each command, dialog step, navigator, page dialog or page that raises one
/// raises one. Taken straight after the call that raised it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceRequest {
    OpenNetlist,
    NewDeck,
    SaveDeckAs,
    SaveNetlistAsDeck,
    ImportVerilogA,
    ImportLtspiceSchematic,
    ImportQspiceSchematic,
    ImportKicadSchematic,
    ExportNetlist,
    ExportDeck,
    ExportDeckFiles,
    GenerateNetlist,
    ShowInNetlist,
    ManageSourceDocument,
    GoToDefinition,
    FindReferences,
    RenameSymbol,
    CompileVerilogA,
    VerilogABuildSettings,
    VerilogAOpenSymbol,
    CreateVerilogADevice,
    ImportVerilogACells,
    SaveVerilogABuildSettings {
        compile: bool,
    },
    SourceDocument(SourceDocumentRequest),
    CommitSymbolRename,
    /// Commit the rewrite of a `.lib` card's section from `original` to
    /// `replacement`, in the include `dependency` names or in the deck itself,
    /// then report `selected`.
    UseLibSection {
        dependency: Option<String>,
        original: String,
        replacement: String,
        selected: String,
    },
    /// Open the New file form over the file at `path`, which the new file is
    /// included from.
    NewSourceFile {
        bundle_id: crate::state::ProjectSourceId,
        path: String,
    },
    /// Open the schematic an instance of the cell is placed in, with the
    /// instance selected and centred.
    OpenCellInstance(rspice_app_state::workbench::app_state::cell_usage::CellInstanceUse),
    /// Open `schematic` with the net `net` selected, lit and centred.
    ShowNetInSchematic {
        schematic: CellViewRef,
        net: String,
    },
    /// Open `schematic` with its SPICE directive note `note` selected and
    /// centred, saying which of its lines (`line`, from 1) wrote the netlist
    /// line, or none for the comments that open and close the note's block.
    ShowDirectiveNote {
        schematic: CellViewRef,
        note: u64,
        line: Option<usize>,
    },
    /// Apply the preferred quick fix at the netlist editor's caret.
    ApplyNetlistQuickFix,
    /// Format the deck or the include the netlist editor shows.
    FormatNetlistDocument,
    /// Save the file in front: the deck, or the include on its tab.
    SaveDeckFile,
    /// Open the file dropped on the netlist page as a deck.
    OpenDroppedDeck(Vec<DroppedFile>),
    /// Run anyway: start the deck's run held for more memory than is free.
    RunAnyway,
}

impl Request for SourceRequest {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// What answering a [`SourceRequest`] leaves to the shell, because it reaches
/// past the source feature's context: opening or importing a netlist or a
/// Verilog-A file through the file workflow, importing an LTspice or QSPICE
/// schematic, showing design's selected instance in the generated deck,
/// opening the compiled module's symbol, creating the drafted device or the
/// imported cells as Design documents, opening a placed instance of the
/// cell, opening a dropped deck, and asking for a file a deck kept as text
/// lacks. Each carries out the request of the same name.
#[derive(Debug)]
pub enum CodeHandOff {
    OpenNetlist,
    NewDeck,
    SaveDeckAs,
    SaveNetlistAsDeck,
    ExportDeck,
    ExportDeckFiles,
    ImportVerilogA,
    ImportLtspiceSchematic,
    ImportQspiceSchematic,
    ImportKicadSchematic,
    ShowInNetlist,
    VerilogAOpenSymbol,
    CreateVerilogADevice,
    ImportVerilogACells,
    OpenCellInstance(rspice_app_state::workbench::app_state::cell_usage::CellInstanceUse),
    ShowNetInSchematic {
        schematic: CellViewRef,
        net: String,
    },
    ShowDirectiveNote {
        schematic: CellViewRef,
        note: u64,
        line: Option<usize>,
    },
    OpenDroppedDeck(Vec<DroppedFile>),
    /// Add file…: ask for the file a line of the deck kept as text names,
    /// and keep it with the deck.
    AddDeckFile(crate::state::netlist_diagnostics::DeckFileRequest),
    /// Run anyway, its run started: keep the project's unsaved work as an
    /// autosave before the run, which needs more memory than is free,
    /// dispatches.
    RunAnyway,
}

/// What the netlist page's editor typed, undid or redid in its frame, which
/// the shell carries out before anything else the frame raised: the editor
/// made its commit while the page drew, so everything answered after the
/// page saw the keystroke committed. Raised in the order the editor made
/// them.
#[derive(Clone, Debug, PartialEq)]
pub enum NetlistEditorRequest {
    /// Commit the text the editor left as the model's netlist source at
    /// the end of its frame over the document `front`, typed on
    /// `cursor_line` at input time `now`, through the ownership guard. A
    /// `new_step` of the editor's history is an edit, not an Undo or Redo.
    Commit {
        front: crate::workbench::documents::netlist_document::NetlistTab,
        cursor_line: usize,
        now: f64,
        new_step: bool,
    },
    /// Take the undo or redo step the editor's own history could not.
    StepHistory(StandardCommand),
}

impl Request for NetlistEditorRequest {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// What the Verilog-A page asks of design once a press on its strip or a
/// Place in <schematic> has done the source feature's part. Raised by the
/// press, and answered by design straight after the call that raised it.
#[derive(Clone, Debug)]
pub enum VerilogAStripRequest {
    /// Update symbol updated the symbol: open `symbol` in the symbol
    /// editor, where it is finished by hand, with the `pins` it gained
    /// selected, ready to be placed.
    OpenUpdatedSymbol {
        symbol: Option<CellViewRef>,
        pins: Vec<String>,
    },
    /// Place in <schematic>: switch to the schematic `target` and arm the
    /// device `binding` there, as the shelf arms a cell.
    Place {
        target: CellViewRef,
        binding: Box<LibraryCellInstance>,
    },
}

impl Request for VerilogAStripRequest {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// What a choice in the source document dialogs, or on a Verilog-A file's
/// row of the Files rail, still needs of the whole application, which the
/// shell carries out as the step that asked returns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceDocumentRequest {
    /// Commit the open New file form.
    CommitNewFile,
}

const ALL: &[CommandPlatform] = &CommandPlatform::ALL;
const DESKTOP: &[CommandPlatform] = CommandPlatform::DESKTOPS;
const DESKTOP_BROWSER: &[CommandPlatform] = CommandPlatform::DESKTOPS_AND_BROWSERS;
const HOST: &[CommandPlatform] = CommandPlatform::HOSTED;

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
const OPEN_NETLIST: &[ShortcutBinding] = &[
    primary(chord(Key::L, true, false, true, "Ctrl+Shift+L"), DESKTOP),
    alternate(chord(Key::L, true, true, true, "Ctrl+Alt+Shift+L"), HOST),
];
const GENERATED_NETLIST: &[ShortcutBinding] = &[
    primary(chord(Key::L, true, false, false, "Ctrl+L"), DESKTOP),
    alternate(chord(Key::L, true, true, false, "Ctrl+Alt+L"), HOST),
];
// The source editor's own keys. Ctrl+D is Duplicate on a schematic too; the
// two contexts never hold focus at once, so the focused surface decides.
const TOGGLE_LINE_COMMENT: &[ShortcutBinding] = &[primary(
    chord(Key::Slash, true, false, false, "Ctrl+/"),
    ALL,
)];
// VS Code's block comment key. On a Mac it writes a letter into the text the
// command acts on, so there the menu reaches it; Word wrap is the same.
const TOGGLE_BLOCK_COMMENT: &[ShortcutBinding] = &[primary(
    chord(Key::A, false, true, true, "Alt+Shift+A"),
    CommandPlatform::ALL_BUT_MACS,
)];
const DUPLICATE_LINE: &[ShortcutBinding] =
    &[primary(chord(Key::D, true, false, false, "Ctrl+D"), ALL)];
const DELETE_LINE: &[ShortcutBinding] = &[primary(
    chord(Key::K, true, false, true, "Ctrl+Shift+K"),
    ALL,
)];
const MOVE_LINE_UP: &[ShortcutBinding] = &[primary(
    chord(Key::ArrowUp, false, true, false, "Alt+Up"),
    ALL,
)];
const MOVE_LINE_DOWN: &[ShortcutBinding] = &[primary(
    chord(Key::ArrowDown, false, true, false, "Alt+Down"),
    ALL,
)];
const GO_TO_MATCHING_BRACKET: &[ShortcutBinding] = &[primary(
    chord(Key::Backslash, true, false, true, "Ctrl+Shift+\\"),
    ALL,
)];
const GO_TO_LINE: &[ShortcutBinding] = &[primary(chord(Key::G, true, false, false, "Ctrl+G"), ALL)];
// VS Code's format key on Linux. Alt+Shift+F, its key elsewhere, types a
// letter on macOS as well as formatting; Ctrl+Shift+I opens a browser's
// developer tools, so, as with F12, it is a desktop key.
const FORMAT_DOCUMENT: &[ShortcutBinding] = &[primary(
    chord(Key::I, true, false, true, "Ctrl+Shift+I"),
    DESKTOP,
)];
// A Mac's browsers change their tab on Command+Shift and a bracket.
const FOLD_SELECTION: &[ShortcutBinding] = &[primary(
    chord(Key::OpenBracket, true, false, true, "Ctrl+Shift+["),
    CommandPlatform::ALL_BUT_MAC_BROWSER,
)];
const UNFOLD_AT_CARET: &[ShortcutBinding] = &[primary(
    chord(Key::CloseBracket, true, false, true, "Ctrl+Shift+]"),
    CommandPlatform::ALL_BUT_MAC_BROWSER,
)];
// The whole document folds on the brackets that fold one region, with Alt.
// A shipped key is one chord, and Ctrl+K, the prefix other editors fold
// everything behind, is the Command Palette: as a prefix it would hold the
// palette back in every source editor until the chord timed out.
const FOLD_ALL: &[ShortcutBinding] = &[primary(
    chord(Key::OpenBracket, true, true, false, "Ctrl+Alt+["),
    ALL,
)];
const UNFOLD_ALL: &[ShortcutBinding] = &[primary(
    chord(Key::CloseBracket, true, true, false, "Ctrl+Alt+]"),
    ALL,
)];
const TOGGLE_WORD_WRAP: &[ShortcutBinding] = &[primary(
    chord(Key::Z, false, true, false, "Alt+Z"),
    CommandPlatform::ALL_BUT_MACS,
)];
// F12 opens a browser's developer tools, so definition and references are
// desktop keys. F2 is Rename selection on a schematic and Rename symbol in
// a focused source editor; as with Ctrl+D the focused surface decides.
const GO_TO_DEFINITION: &[ShortcutBinding] = &[primary(
    chord(Key::F12, false, false, false, "F12"),
    DESKTOP,
)];
const FIND_REFERENCES: &[ShortcutBinding] = &[primary(
    chord(Key::F12, false, false, true, "Shift+F12"),
    DESKTOP,
)];
const RENAME_SYMBOL: &[ShortcutBinding] = &[primary(
    chord(Key::F2, false, false, false, "F2"),
    DESKTOP_BROWSER,
)];
// Beside the language keys on F12: from a line of the generated netlist to
// what the schematic drew it from. A browser leaves Alt+F12 to the page.
const SHOW_IN_SCHEMATIC: &[ShortcutBinding] = &[primary(
    chord(Key::F12, false, true, false, "Alt+F12"),
    DESKTOP_BROWSER,
)];
// A hover's answer at the caret. A browser keeps Ctrl+Shift+H for its
// history, so there the menus reach it.
const SHOW_VALUE_AT_CARET: &[ShortcutBinding] = &[primary(
    chord(Key::H, true, false, true, "Ctrl+Shift+H"),
    DESKTOP,
)];
// F8 also steps through a drawing's violations; with a source editor focused
// the editor's context outranks the workspace's, so the key follows focus.
const NEXT_PROBLEM: &[ShortcutBinding] = &[primary(chord(Key::F8, false, false, false, "F8"), ALL)];
const PREVIOUS_PROBLEM: &[ShortcutBinding] =
    &[primary(chord(Key::F8, false, false, true, "Shift+F8"), ALL)];
// The build keys of Visual Studio and VS Code. A browser keeps Ctrl+Shift+B
// for its bookmarks bar, so there F7 is the only one.
const COMPILE_VERILOGA: &[ShortcutBinding] = &[
    primary(chord(Key::F7, false, false, false, "F7"), ALL),
    alternate(chord(Key::B, true, false, true, "Ctrl+Shift+B"), DESKTOP),
];
// Ctrl+F in a focused source editor finds in that source; on a drawing it
// finds in the design. As with Ctrl+D the focused surface decides.
const FIND_CODE_DOCUMENT: &[ShortcutBinding] =
    &[primary(chord(Key::F, true, false, false, "Ctrl+F"), ALL)];
// A browser keeps Ctrl+H for its history, so there the menu reaches it, as
// the schematic's Find and replace does.
// Command+H hides a Mac's application, where Replace is Option+Command+F.
const REPLACE_IN_CODE_DOCUMENT: &[ShortcutBinding] = &[
    primary(
        chord(Key::H, true, false, false, "Ctrl+H"),
        CommandPlatform::WINDOWS_AND_LINUX,
    ),
    primary(
        chord(Key::F, true, true, false, "\u{2325}\u{2318}F"),
        CommandPlatform::MAC,
    ),
];
// As on a drawing, and in most editors.
const FIND_NEXT_IN_CODE: &[ShortcutBinding] = &[primary(
    chord(Key::F3, false, false, false, "F3"),
    DESKTOP_BROWSER,
)];
const FIND_PREVIOUS_IN_CODE: &[ShortcutBinding] = &[primary(
    chord(Key::F3, false, false, true, "Shift+F3"),
    DESKTOP_BROWSER,
)];

/// New deck's name: on the desktop it asks where the new file goes; where
/// there is no file system it makes the deck at once.
#[must_use]
pub const fn new_deck_label(browser: bool) -> &'static str {
    if browser {
        "New deck"
    } else {
        "New deck\u{2026}"
    }
}

impl SourceCommand {
    /// Every command the registry lists, in the feature's own order.
    pub const ALL: [Self; 56] = [
        Self::NewVerilogADevice,
        Self::OpenNetlist,
        Self::NewDeck,
        Self::SaveDeckAs,
        Self::SaveNetlistAsDeck,
        Self::ImportVerilogA,
        Self::ImportLtspiceSchematic,
        Self::ImportQspiceSchematic,
        Self::ImportKicadSchematic,
        Self::ExportNetlist,
        Self::ExportDeck,
        Self::ExportDeckFiles,
        Self::GenerateNetlist,
        Self::ShowInNetlist,
        Self::ShowInSchematic,
        Self::PlotNodeVoltage,
        Self::PlotDeviceCurrent,
        Self::FindCodeDocument,
        Self::ReplaceInCodeDocument,
        Self::FindNextInCode,
        Self::FindPreviousInCode,
        Self::ShowRunDeck,
        Self::ManageSourceDocument,
        Self::ToggleLineComment,
        Self::ToggleBlockComment,
        Self::IndentLines,
        Self::OutdentLines,
        Self::DuplicateLine,
        Self::DeleteLine,
        Self::MoveLineUp,
        Self::MoveLineDown,
        Self::GoToMatchingBracket,
        Self::GoToLine,
        Self::NextProblem,
        Self::PreviousProblem,
        Self::ShowProblemAtCaret,
        Self::ShowValueAtCaret,
        Self::FormatDocument,
        Self::FoldSelection,
        Self::UnfoldAtCaret,
        Self::FoldAll,
        Self::UnfoldAll,
        Self::ToggleWordWrap,
        Self::GoToDefinition,
        Self::FindReferences,
        Self::RenameSymbol,
        Self::SignatureHelp,
        Self::WorkspaceSymbols,
        Self::ApplyQuickFix,
        Self::RebuildNetlist,
        Self::CompareGeneratedRevisions,
        Self::CompileVerilogA,
        Self::CancelVerilogACompile,
        Self::VerilogABuildSettings,
        Self::VerilogAOpenSymbol,
        Self::VerilogAPlace,
    ];

    /// The key a shortcut profile names this command by.
    pub const fn key(self) -> CommandKey {
        match self {
            Self::NewVerilogADevice => ids::NEW_VERILOGA_DEVICE,
            Self::OpenNetlist => ids::OPEN_NETLIST,
            Self::NewDeck => CommandKey::new("new-deck"),
            Self::SaveDeckAs => CommandKey::new("save-deck-as"),
            Self::SaveNetlistAsDeck => CommandKey::new("save-netlist-as-deck"),
            Self::ImportVerilogA => CommandKey::new("import-veriloga"),
            Self::ImportLtspiceSchematic => CommandKey::new("import-ltspice-schematic"),
            Self::ImportQspiceSchematic => CommandKey::new("import-qspice-schematic"),
            Self::ImportKicadSchematic => CommandKey::new("import-kicad-schematic"),
            Self::ExportNetlist => CommandKey::new("export-netlist-spice"),
            Self::ExportDeck => CommandKey::new("export-deck"),
            Self::ExportDeckFiles => CommandKey::new("export-deck-files"),
            Self::GenerateNetlist => CommandKey::new("generated-netlist"),
            Self::ShowInNetlist => ids::SHOW_IN_NETLIST,
            Self::ShowInSchematic => CommandKey::new("show-in-schematic"),
            Self::PlotNodeVoltage => CommandKey::new("plot-node-voltage"),
            Self::PlotDeviceCurrent => CommandKey::new("plot-device-current"),
            Self::FindCodeDocument => CommandKey::new("find-code"),
            Self::ReplaceInCodeDocument => CommandKey::new("replace-code"),
            Self::FindNextInCode => CommandKey::new("find-next-code"),
            Self::FindPreviousInCode => CommandKey::new("find-previous-code"),
            Self::ShowRunDeck => ids::SHOW_RUN_DECK,
            Self::ManageSourceDocument => CommandKey::new("manage-source-document"),
            Self::ToggleLineComment => CommandKey::new("toggle-line-comment"),
            Self::ToggleBlockComment => CommandKey::new("toggle-block-comment"),
            Self::IndentLines => CommandKey::new("indent-lines"),
            Self::OutdentLines => CommandKey::new("outdent-lines"),
            Self::DuplicateLine => CommandKey::new("duplicate-line"),
            Self::DeleteLine => CommandKey::new("delete-line"),
            Self::MoveLineUp => CommandKey::new("move-line-up"),
            Self::MoveLineDown => CommandKey::new("move-line-down"),
            Self::GoToMatchingBracket => CommandKey::new("go-to-matching-bracket"),
            Self::GoToLine => CommandKey::new("go-to-line"),
            Self::NextProblem => CommandKey::new("next-problem"),
            Self::PreviousProblem => CommandKey::new("previous-problem"),
            Self::ShowProblemAtCaret => CommandKey::new("show-problem-at-caret"),
            Self::ShowValueAtCaret => CommandKey::new("show-value-at-caret"),
            Self::FormatDocument => CommandKey::new("format-document"),
            Self::FoldSelection => CommandKey::new("fold-selection"),
            Self::UnfoldAtCaret => CommandKey::new("unfold-at-caret"),
            Self::FoldAll => CommandKey::new("fold-all"),
            Self::UnfoldAll => CommandKey::new("unfold-all"),
            Self::ToggleWordWrap => CommandKey::new("toggle-word-wrap"),
            Self::GoToDefinition => CommandKey::new("go-to-definition"),
            Self::FindReferences => CommandKey::new("find-references"),
            Self::RenameSymbol => CommandKey::new("rename-symbol"),
            Self::SignatureHelp => CommandKey::new("signature-help"),
            Self::WorkspaceSymbols => CommandKey::new("workspace-symbols"),
            Self::ApplyQuickFix => CommandKey::new("apply-quick-fix"),
            Self::RebuildNetlist => CommandKey::new("rebuild-generated-netlist"),
            Self::CompareGeneratedRevisions => CommandKey::new("compare-generated-revisions"),
            Self::CompileVerilogA => ids::COMPILE_VERILOG_A,
            Self::CancelVerilogACompile => CommandKey::new("veriloga-cancel"),
            Self::VerilogABuildSettings => CommandKey::new("veriloga-build-settings"),
            Self::VerilogAOpenSymbol => CommandKey::new("veriloga-open-symbol"),
            Self::VerilogAPlace => CommandKey::new("veriloga-place"),
        }
    }

    /// The command `key` names; `None` for a key the feature does not
    /// declare.
    pub fn from_key(key: CommandKey) -> Option<Self> {
        Self::ALL.into_iter().find(|command| command.key() == key)
    }

    /// What this command asks of a source editor when one is the document on
    /// screen: the same thing its shortcut does with the editor focused.
    pub const fn source_editor_request(self) -> Option<SourceEditorRequest> {
        Some(match self {
            Self::ToggleLineComment => {
                SourceEditorRequest::Structural(StructuralCommand::ToggleComment)
            }
            Self::ToggleBlockComment => {
                SourceEditorRequest::Structural(StructuralCommand::ToggleBlockComment)
            }
            Self::IndentLines => SourceEditorRequest::Structural(StructuralCommand::Indent),
            Self::OutdentLines => SourceEditorRequest::Structural(StructuralCommand::Outdent),
            Self::DuplicateLine => {
                SourceEditorRequest::Structural(StructuralCommand::DuplicateLine)
            }
            Self::DeleteLine => SourceEditorRequest::Structural(StructuralCommand::DeleteLine),
            Self::MoveLineUp => SourceEditorRequest::Structural(StructuralCommand::MoveLineUp),
            Self::MoveLineDown => SourceEditorRequest::Structural(StructuralCommand::MoveLineDown),
            Self::GoToMatchingBracket => {
                SourceEditorRequest::Structural(StructuralCommand::MatchBracket)
            }
            Self::GoToLine => SourceEditorRequest::GoToLine,
            Self::FindCodeDocument => SourceEditorRequest::Find { replace: false },
            Self::ReplaceInCodeDocument => SourceEditorRequest::Find { replace: true },
            Self::FindNextInCode => SourceEditorRequest::FindStep { forward: true },
            Self::FindPreviousInCode => SourceEditorRequest::FindStep { forward: false },
            Self::FormatDocument => SourceEditorRequest::FormatDocument,
            Self::FoldSelection => SourceEditorRequest::View(EditorViewCommand::FoldSelection),
            Self::UnfoldAtCaret => SourceEditorRequest::View(EditorViewCommand::UnfoldAtCaret),
            Self::FoldAll => SourceEditorRequest::View(EditorViewCommand::FoldAll),
            Self::UnfoldAll => SourceEditorRequest::View(EditorViewCommand::UnfoldAll),
            _ => return None,
        })
    }

    /// Whether this command exists only for the source editor in front of the
    /// reader. Elsewhere it is not offered, rather than offered disabled.
    ///
    /// Find is the exception: its key acts in the focused editor, but the
    /// command searches whichever code page is on screen, from its toolbar
    /// and the palette as well.
    pub const fn source_editor_only(self) -> bool {
        matches!(self.context(), ShortcutContext::SourceEditor)
            && !matches!(self, Self::FindCodeDocument)
    }

    /// Whether the command steps through the matches of the editor's search,
    /// which its find bar's search field takes the key of as the text does.
    #[must_use]
    pub const fn steps_through_matches(self) -> bool {
        matches!(self, Self::FindNextInCode | Self::FindPreviousInCode)
    }

    /// The language-service group: offered only where the document's
    /// language service can answer it.
    pub const fn navigates_source_language(self) -> bool {
        matches!(
            self,
            Self::GoToDefinition | Self::FindReferences | Self::RenameSymbol
        )
    }

    /// Where the command's shortcut is live: the source editor's own
    /// commands in a focused source editor, the jump to the deck on the
    /// design canvas, and everything else anywhere.
    const fn context(self) -> ShortcutContext {
        match self {
            Self::ToggleLineComment
            | Self::ToggleBlockComment
            | Self::IndentLines
            | Self::OutdentLines
            | Self::DuplicateLine
            | Self::DeleteLine
            | Self::MoveLineUp
            | Self::MoveLineDown
            | Self::GoToMatchingBracket
            | Self::GoToLine
            | Self::NextProblem
            | Self::PreviousProblem
            | Self::ShowProblemAtCaret
            | Self::ShowValueAtCaret
            | Self::FormatDocument
            | Self::FoldSelection
            | Self::UnfoldAtCaret
            | Self::FoldAll
            | Self::UnfoldAll
            | Self::ToggleWordWrap
            | Self::GoToDefinition
            | Self::FindReferences
            | Self::RenameSymbol
            | Self::SignatureHelp
            | Self::WorkspaceSymbols
            | Self::ApplyQuickFix
            | Self::ShowInSchematic
            | Self::PlotNodeVoltage
            | Self::PlotDeviceCurrent
            | Self::FindCodeDocument
            | Self::ReplaceInCodeDocument
            | Self::FindNextInCode
            | Self::FindPreviousInCode => ShortcutContext::SourceEditor,
            Self::ShowInNetlist => ShortcutContext::DesignWorkspace,
            _ => ShortcutContext::Global,
        }
    }

    const fn bindings(self) -> &'static [ShortcutBinding] {
        match self {
            Self::OpenNetlist => OPEN_NETLIST,
            Self::GenerateNetlist => GENERATED_NETLIST,
            Self::ToggleLineComment => TOGGLE_LINE_COMMENT,
            Self::ToggleBlockComment => TOGGLE_BLOCK_COMMENT,
            // Tab and Shift+Tab stay the focused editor's own keys.
            Self::IndentLines | Self::OutdentLines => NONE,
            Self::DuplicateLine => DUPLICATE_LINE,
            Self::DeleteLine => DELETE_LINE,
            Self::MoveLineUp => MOVE_LINE_UP,
            Self::MoveLineDown => MOVE_LINE_DOWN,
            Self::GoToMatchingBracket => GO_TO_MATCHING_BRACKET,
            Self::GoToLine => GO_TO_LINE,
            Self::FormatDocument => FORMAT_DOCUMENT,
            Self::NextProblem => NEXT_PROBLEM,
            Self::PreviousProblem => PREVIOUS_PROBLEM,
            Self::ShowValueAtCaret => SHOW_VALUE_AT_CARET,
            Self::FoldSelection => FOLD_SELECTION,
            Self::UnfoldAtCaret => UNFOLD_AT_CARET,
            Self::FoldAll => FOLD_ALL,
            Self::UnfoldAll => UNFOLD_ALL,
            Self::ToggleWordWrap => TOGGLE_WORD_WRAP,
            Self::GoToDefinition => GO_TO_DEFINITION,
            Self::FindReferences => FIND_REFERENCES,
            Self::RenameSymbol => RENAME_SYMBOL,
            Self::ShowInSchematic => SHOW_IN_SCHEMATIC,
            Self::FindCodeDocument => FIND_CODE_DOCUMENT,
            Self::ReplaceInCodeDocument => REPLACE_IN_CODE_DOCUMENT,
            Self::FindNextInCode => FIND_NEXT_IN_CODE,
            Self::FindPreviousInCode => FIND_PREVIOUS_IN_CODE,
            Self::CompileVerilogA => COMPILE_VERILOGA,
            _ => NONE,
        }
    }

    /// What the command declares about itself. Every one is in the palette.
    /// The commands that act on a project need one open, and the ones that
    /// open a file or a new device wait for a project operation in flight.
    /// The generated deck and the jump to it commit a pending inspector edit
    /// before they act, and the generated deck keeps the chord whose desktop
    /// key a browser keeps for itself.
    pub const fn declared_spec(self) -> CommandSpec {
        let palette = CommandFlags::PALETTE_VISIBLE;
        let open = palette.with(CommandFlags::REQUIRES_OPEN_PROJECT, true);
        let opens_file = palette.with(CommandFlags::BLOCKED_BY_PROJECT_OPERATION, true);
        let imports = open.with(CommandFlags::BLOCKED_BY_PROJECT_OPERATION, true);
        let navigates = open.with(CommandFlags::COMMITS_INSPECTOR_EDIT, true);
        // Greyed with a reason its key still says when pressed.
        let says = palette.with(CommandFlags::STATES_ITS_REFUSAL, true);
        let (label, group, flags) = match self {
            Self::NewVerilogADevice => ("New Verilog-A device\u{2026}", "File", imports),
            Self::OpenNetlist => ("Open deck\u{2026}", "File", opens_file),
            Self::NewDeck => (
                new_deck_label(cfg!(target_arch = "wasm32")),
                "File",
                opens_file,
            ),
            Self::SaveDeckAs => ("Save deck as\u{2026}", "File", imports),
            Self::SaveNetlistAsDeck => ("New deck from netlist\u{2026}", "File", imports),
            Self::ImportVerilogA => ("Import Verilog/Verilog-A/AMS\u{2026}", "File", imports),
            // With no project open the import makes one, as opening a deck does.
            Self::ImportLtspiceSchematic => {
                ("Import LTspice schematic\u{2026}", "File", opens_file)
            }
            Self::ImportQspiceSchematic => ("Import QSPICE schematic\u{2026}", "File", opens_file),
            Self::ImportKicadSchematic => ("Import KiCad schematic\u{2026}", "File", opens_file),
            Self::ExportNetlist => ("Export netlist\u{2026}", "File", open),
            Self::ExportDeck => ("Export deck\u{2026}", "File", open),
            Self::ExportDeckFiles => ("Export deck and files (ZIP)\u{2026}", "File", open),
            Self::GenerateNetlist => (
                "Open generated netlist",
                "Simulate",
                navigates.with(CommandFlags::PRIMARY_RESERVED_BY_BROWSER, true),
            ),
            Self::ShowInNetlist => ("Show in netlist", "Design", navigates),
            Self::ShowInSchematic => ("Show in schematic", "Netlist", navigates),
            Self::PlotNodeVoltage => ("Plot node voltage", "Netlist", open),
            Self::PlotDeviceCurrent => ("Plot device current", "Netlist", open),
            Self::FindCodeDocument => ("Find in document\u{2026}", "Code", palette),
            Self::ReplaceInCodeDocument => ("Replace in document\u{2026}", "Code", palette),
            Self::FindNextInCode => ("Find next match", "Code", palette),
            Self::FindPreviousInCode => ("Find previous match", "Code", palette),
            Self::ShowRunDeck => ("Show deck", "Simulate", navigates),
            Self::ManageSourceDocument => ("Include folders\u{2026}", "Netlist", palette),
            Self::ToggleLineComment => ("Toggle line comment", "Edit", palette),
            Self::ToggleBlockComment => ("Toggle block comment", "Edit", palette),
            Self::IndentLines => ("Indent lines", "Edit", palette),
            Self::OutdentLines => ("Outdent lines", "Edit", palette),
            Self::DuplicateLine => ("Duplicate line", "Edit", palette),
            Self::DeleteLine => ("Delete line", "Edit", palette),
            Self::MoveLineUp => ("Move line up", "Edit", palette),
            Self::MoveLineDown => ("Move line down", "Edit", palette),
            Self::GoToMatchingBracket => ("Go to matching bracket", "Edit", palette),
            Self::GoToLine => ("Go to line\u{2026}", "Edit", palette),
            Self::NextProblem => ("Next problem", "Edit", says),
            Self::PreviousProblem => ("Previous problem", "Edit", says),
            Self::ShowProblemAtCaret => ("Show problem at caret", "Edit", palette),
            Self::ShowValueAtCaret => ("Show value", "Netlist", palette),
            Self::FormatDocument => ("Format document", "Edit", says),
            Self::FoldSelection => ("Fold selection", "View", palette),
            Self::UnfoldAtCaret => ("Unfold at caret", "View", palette),
            Self::FoldAll => ("Fold all", "View", palette),
            Self::UnfoldAll => ("Unfold all", "View", palette),
            Self::ToggleWordWrap => ("Word wrap", "View", palette),
            Self::GoToDefinition => ("Go to definition", "Code", says),
            Self::FindReferences => ("Find references", "Code", says),
            Self::RenameSymbol => ("Rename symbol\u{2026}", "Code", says),
            Self::SignatureHelp => ("Signature help", "Code", says),
            Self::WorkspaceSymbols => ("Find symbol\u{2026}", "Code", says),
            Self::ApplyQuickFix => ("Apply quick fix", "Code", says),
            Self::RebuildNetlist => ("Rebuild netlist", "Netlist", says),
            Self::CompareGeneratedRevisions => {
                ("Compare with earlier build\u{2026}", "Netlist", palette)
            }
            Self::CompileVerilogA => ("Compile Verilog-A/AMS", "Verilog-A", open),
            Self::CancelVerilogACompile => ("Cancel Verilog-A/AMS compile", "Verilog-A", open),
            Self::VerilogABuildSettings => ("Build settings\u{2026}", "Verilog-A", open),
            Self::VerilogAOpenSymbol => ("Open symbol", "Verilog-A", open),
            // Named by the schematic it places in wherever it is shown.
            Self::VerilogAPlace => ("Place in schematic", "Verilog-A", open),
        };
        CommandSpec {
            key: self.key(),
            label,
            group,
            flags,
            context: self.context(),
            bindings: self.bindings(),
            owner: CommandOwner::Code,
        }
    }
}

#[cfg(test)]
mod tests {
    use egui::os::OperatingSystem;
    use egui::{Key, Modifiers};

    use super::{CommandPlatform, SourceCommand};
    use crate::workbench::text_editor::virtual_text_editor::keeps_key;

    /// Command as macOS reports it: the physical key and the portable flag.
    const MAC_COMMAND: Modifiers = Modifiers {
        alt: false,
        ctrl: false,
        shift: false,
        mac_cmd: true,
        command: true,
    };

    /// No key of a command the source editor answers is one the editor
    /// keeps for itself, on any desktop system: neither one of its key map's
    /// nor one its completion or zoom takes before a command could.
    #[test]
    fn no_editor_command_key_is_one_the_editor_keeps_for_itself() {
        let control = |os: OperatingSystem| {
            if os == OperatingSystem::Mac {
                MAC_COMMAND
            } else {
                Modifiers::COMMAND
            }
        };
        // Completion, signature help and the text size, as the editor and
        // its assist read them.
        let kept = |os: OperatingSystem| {
            [
                (Key::Space, Modifiers::CTRL),
                (Key::Space, Modifiers::CTRL | Modifiers::SHIFT),
                (Key::Equals, control(os)),
                (Key::Plus, control(os)),
                (Key::Minus, control(os)),
                (Key::F10, Modifiers::SHIFT),
            ]
        };
        let mut clashes = Vec::new();
        let commands = SourceCommand::ALL.into_iter().filter(|command| {
            command.source_editor_only() || *command == SourceCommand::FindCodeDocument
        });
        for command in commands {
            let spec = command.declared_spec();
            for binding in spec.bindings {
                let chord = binding.chord;
                for os in [
                    OperatingSystem::Windows,
                    OperatingSystem::Nix,
                    OperatingSystem::Mac,
                ] {
                    let there = |platform: &CommandPlatform| platform.is_mac() == os.is_mac();
                    if !binding.platforms.iter().any(there) {
                        continue;
                    }
                    let mut modifiers = Modifiers {
                        alt: chord.alt,
                        ctrl: chord.control,
                        shift: chord.shift,
                        ..Modifiers::NONE
                    };
                    if chord.primary {
                        modifiers |= control(os);
                    }
                    let taken = keeps_key(os, chord.key, modifiers)
                        || kept(os).contains(&(chord.key, modifiers));
                    if taken {
                        clashes.push(format!("{} {} on {os:?}", spec.label, chord.label));
                    }
                }
            }
        }
        assert!(clashes.is_empty(), "{clashes:?}");
    }
}
