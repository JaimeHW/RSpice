//! What each application menu holds, written down as entries the menu
//! renderer draws and a test can read. The source editor's rows, of Edit,
//! View's Folding and its right-click menu, are the source feature's
//! (`code::SOURCE_EDIT_MENU` and its neighbours).

use crate::workbench::commands::vocabulary::ShellCommand;
use rspice_app_cloud::workbench::cloud::commands::CloudCommand;
use rspice_app_code::workbench::code::commands::SourceCommand;
use rspice_app_code::workbench::code::{SOURCE_EDIT_MENU, SOURCE_VIEW_ROWS};
use rspice_app_design::schematic::view::sheet_visibility::{
    SchematicObjectKind, SelectionFilterKind,
};
use rspice_app_design::workbench::design::commands::DesignCommand;
use rspice_app_hardcopy::workbench::hardcopy::commands::HardcopyCommand;
use rspice_app_models::workbench::models::commands::ModelsCommand;
use rspice_app_project::workbench::project::commands::ProjectCommand;
use rspice_app_project::workbench::project::workspace_state::ProjectPage;
use rspice_app_results::workbench::documents::result_document::ResultViewer;
use rspice_app_results::workbench::results::commands::{AtPointer, OneAxisZoom, ResultsCommand};
use rspice_app_settings::workbench::settings::commands::SettingsCommand;
use rspice_app_sheets::workbench::sheets::commands::SheetsCommand;
use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;
use rspice_app_state::state::SimulationPage;
use rspice_app_state::state::VerificationPage;
use rspice_app_state::state::command_catalog::CommandKey;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::chrome::title_bar::application_menus::ApplicationMenu;
use rspice_app_workbench::workbench::chrome::title_bar::menu_entries::MenuEntry::Separator;
use rspice_app_workbench::workbench::chrome::title_bar::menu_entries::{MenuContext, MenuEntry};
use rspice_app_workbench::workbench::framework::command_registry::WorkbenchCommand;
use rspice_schematic_editor::symbol_editor::session::SymbolGridSpacing;
use rspice_ui_kit::panels::WorkbenchIcon;

/// The command's row under the vocabulary's label.
const fn command(command: ShellCommand) -> MenuEntry {
    MenuEntry::command(command.key())
}

/// The command's row under a label of the menu's own.
const fn command_as(command: ShellCommand, label: &'static str) -> MenuEntry {
    MenuEntry::command_as(command.key(), label)
}

/// The routed command's row under the label the workbench declares.
const fn workbench(command: WorkbenchCommand) -> MenuEntry {
    MenuEntry::command(command.key())
}

/// The routed command's row under a label of the menu's own.
const fn workbench_as(command: WorkbenchCommand, label: &'static str) -> MenuEntry {
    MenuEntry::command_as(command.key(), label)
}

/// The sheets feature's command's row under the label it declares.
const fn sheets(command: SheetsCommand) -> MenuEntry {
    MenuEntry::command(command.key())
}

/// The results feature's command's row under the label it declares.
const fn results(command: ResultsCommand) -> MenuEntry {
    MenuEntry::command(command.key())
}

/// The settings feature's command's row under the label it declares.
const fn settings(command: SettingsCommand) -> MenuEntry {
    MenuEntry::command(command.key())
}

/// The hardcopy feature's command's row under the label it declares.
const fn hardcopy(command: HardcopyCommand) -> MenuEntry {
    MenuEntry::command(command.key())
}

/// The cloud feature's command's row under the label it declares.
const fn cloud(command: CloudCommand) -> MenuEntry {
    MenuEntry::command(command.key())
}

/// The models feature's command's row under the label it declares.
const fn models(command: ModelsCommand) -> MenuEntry {
    MenuEntry::command(command.key())
}

/// The simulate feature's command's row under the label it declares.
const fn simulate(command: SimulateCommand) -> MenuEntry {
    MenuEntry::command(command.key())
}

/// The source feature's command's row under the label it declares.
const fn code(command: SourceCommand) -> MenuEntry {
    MenuEntry::command(command.key())
}

/// The design feature's command's row under the label it declares.
const fn design(command: DesignCommand) -> MenuEntry {
    MenuEntry::command(command.key())
}

/// The design feature's command's row under a label of the menu's own.
const fn design_as(command: DesignCommand, label: &'static str) -> MenuEntry {
    MenuEntry::command_as(command.key(), label)
}

/// The project feature's command's row under the label it declares.
const fn project(command: ProjectCommand) -> MenuEntry {
    MenuEntry::command(command.key())
}

/// What the application menu `menu` holds.
pub(in crate::workbench) const fn application_menu_entries(
    menu: ApplicationMenu,
) -> &'static [MenuEntry] {
    match menu {
        ApplicationMenu::File => FILE_MENU,
        ApplicationMenu::Edit => EDIT_MENU,
        ApplicationMenu::View => VIEW_MENU,
        ApplicationMenu::Design => DESIGN_MENU,
        ApplicationMenu::Simulate => SIMULATE_MENU,
        ApplicationMenu::Results => RESULTS_MENU,
        ApplicationMenu::Verify => VERIFY_MENU,
        ApplicationMenu::Tools => TOOLS_MENU,
        ApplicationMenu::Window => WINDOW_MENU,
        ApplicationMenu::Help => HELP_MENU,
    }
}

/// File makes, opens, closes, keeps, brings in and sends out: the project,
/// its cells and the documents open on them.
///
/// Its 35 rows have 23 letters among their labels to give as access keys:
/// New deck, Open from cloud, Open from Web, Save a copy, Save to cloud,
/// Versions in the cloud, Pack with results, Save deck as, Project
/// properties, Add model folder, Published pages and Live session (whose
/// every letter another row holds) go without. Manage source document is
/// there only while a source editor is in front, and Add model folder only in
/// a browser. Versions in the cloud takes the place of Save to cloud once the
/// project is there.
const FILE_MENU: &[MenuEntry] = &[
    project(ProjectCommand::NewProject).access('N'),
    project(ProjectCommand::NewCell).access('W'),
    project(ProjectCommand::NewView).access('V'),
    code(SourceCommand::NewVerilogADevice).access('G'),
    code(SourceCommand::NewDeck),
    Separator,
    // A schematic file is opened as a document of its own only on the start
    // screen; inside a project it is imported as a new cell view.
    MenuEntry::Only(
        MenuContext::NoProject,
        &[project(ProjectCommand::OpenSchematic).access('M')],
    ),
    project(ProjectCommand::OpenProject).access('O'),
    #[cfg(target_arch = "wasm32")]
    project(ProjectCommand::OpenProjectCopy),
    cloud(CloudCommand::OpenFromCloud),
    code(SourceCommand::OpenNetlist).access('K'),
    cloud(CloudCommand::OpenFromWeb),
    MenuEntry::submenu("Open recent", OPEN_RECENT_MENU).access('R'),
    Separator,
    command(ShellCommand::CloseActiveDocument).access('C'),
    command(ShellCommand::CloseOtherDocuments).access('H'),
    command(ShellCommand::CloseAllDocuments).access('L'),
    project(ProjectCommand::CloseProject).access('J'),
    Separator,
    project(ProjectCommand::Save).access('S'),
    project(ProjectCommand::SaveAs).access('A'),
    project(ProjectCommand::SaveCopy),
    cloud(CloudCommand::SaveToCloud),
    cloud(CloudCommand::CloudVersions),
    project(ProjectCommand::PackWithResults),
    code(SourceCommand::SaveDeckAs),
    code(SourceCommand::SaveNetlistAsDeck).access('T'),
    MenuEntry::Only(
        MenuContext::DeckEditor,
        &[code(SourceCommand::ManageSourceDocument).access('U')],
    ),
    command(ShellCommand::RevertActiveDocument).access('D'),
    project(ProjectCommand::Properties),
    Separator,
    models(ModelsCommand::AddModelFile).access('F'),
    models(ModelsCommand::AddModelFolder),
    MenuEntry::submenu("Import", IMPORT_MENU).access('I'),
    MenuEntry::submenu("Export", EXPORT_MENU).access('E'),
    Separator,
    cloud(CloudCommand::Publish).access('B'),
    cloud(CloudCommand::PublishedPages),
    cloud(CloudCommand::LiveSession),
    Separator,
    hardcopy(HardcopyCommand::PrintHardcopy).access('P'),
    MenuEntry::Only(
        MenuContext::ExitInFileMenu,
        &[Separator, command(ShellCommand::Exit).access('X')],
    ),
];

/// The files opened lately, newest first, then the launcher holding every
/// project.
const OPEN_RECENT_MENU: &[MenuEntry] = &[
    MenuEntry::RecentFiles(ProjectCommand::OpenProject.key()),
    Separator,
    MenuEntry::command_as(
        ProjectCommand::ProjectLauncher.key(),
        "All projects\u{2026}",
    )
    .access('A'),
];

const IMPORT_MENU: &[MenuEntry] = &[
    MenuEntry::command_as(SourceCommand::ImportVerilogA.key(), "Verilog-A\u{2026}").access('V'),
    MenuEntry::command_as(
        SourceCommand::ImportLtspiceSchematic.key(),
        "LTspice schematic (.asc)\u{2026}",
    )
    .access('L'),
    // A symbol becomes a cell of the open project's libraries.
    MenuEntry::Only(
        MenuContext::ProjectOpen,
        &[MenuEntry::command_as(
            DesignCommand::ImportLtspiceSymbol.key(),
            "LTspice symbol (.asy)\u{2026}",
        )
        .access('S')],
    ),
    MenuEntry::command_as(
        SourceCommand::ImportQspiceSchematic.key(),
        "QSPICE schematic (.qsch)\u{2026}",
    )
    .access('Q'),
    MenuEntry::command_as(
        SourceCommand::ImportKicadSchematic.key(),
        "KiCad schematic (.kicad_sch)\u{2026}",
    )
    .access('K'),
    MenuEntry::command_as(
        ResultsCommand::ImportResultDataset.key(),
        "Result dataset\u{2026}",
    )
    .access('R'),
    MenuEntry::Only(
        MenuContext::ProjectOpen,
        &[MenuEntry::command_as(
            ProjectCommand::OpenSchematic.key(),
            "Schematic into new cell view\u{2026}",
        )
        .access('C')],
    ),
];

const EXPORT_MENU: &[MenuEntry] = &[
    MenuEntry::command_as(
        HardcopyCommand::ExportActiveView.key(),
        "Image or PDF\u{2026}",
    )
    .access('I'),
    MenuEntry::command_as(SourceCommand::ExportNetlist.key(), "SPICE netlist\u{2026}").access('S'),
    MenuEntry::command_as(
        ResultsCommand::ExportWaveformsCsv.key(),
        "Result dataset\u{2026}",
    )
    .access('D'),
    MenuEntry::command_as(SourceCommand::ExportDeck.key(), "Deck\u{2026}").access('K'),
    MenuEntry::command_as(
        SourceCommand::ExportDeckFiles.key(),
        "Deck and files (ZIP)\u{2026}",
    )
    .access('Z'),
];

/// Edit acts on what the page shows: with a source editor as the document,
/// on its text, in the groups the editor's own command table gives; otherwise
/// on the drawing's selection.
const EDIT_MENU: &[MenuEntry] = &[
    MenuEntry::Only(MenuContext::SourceEditor, SOURCE_EDIT_MENU),
    MenuEntry::Only(MenuContext::Drawing, DRAWING_EDIT_MENU),
    // On macOS, Settings is the RSpice menu's.
    MenuEntry::Only(
        MenuContext::NoApplicationMenu,
        &[
            Separator,
            settings(SettingsCommand::Preferences).access('N'),
        ],
    ),
];

/// Edit over a drawing. Its 25 rows have 21 letters to give as access keys:
/// Deselect all, the Select and Selection filter submenus and Find previous
/// go without. A symbol view shows the 13 that act on its own pins, shapes
/// and labels.
const DRAWING_EDIT_MENU: &[MenuEntry] = &[
    workbench(WorkbenchCommand::Undo).access('U'),
    workbench(WorkbenchCommand::Redo).access('R'),
    command(ShellCommand::RepeatLastCommand).access('L'),
    Separator,
    workbench(WorkbenchCommand::Cut).access('T'),
    workbench(WorkbenchCommand::Copy).access('C'),
    // A picture of the selection or the view, for a document or a message.
    hardcopy(HardcopyCommand::CopyAsImage).access('G'),
    workbench(WorkbenchCommand::Paste).access('P'),
    workbench(WorkbenchCommand::Duplicate).access('E'),
    workbench(WorkbenchCommand::Delete).access('D'),
    Separator,
    workbench(WorkbenchCommand::SelectAll).access('A'),
    workbench(WorkbenchCommand::DeselectAll),
    // A symbol view's objects are its own; these kinds are a schematic's.
    MenuEntry::Only(
        MenuContext::NotSymbolOrSourceView,
        &[
            MenuEntry::submenu("Select", SELECT_MENU),
            MenuEntry::submenu("Selection filter", SELECTION_FILTER_MENU),
        ],
    ),
    Separator,
    // What is done to the selection, then to one object, then finding one.
    // A symbol's objects are edited in the Inspector, and a symbol has no
    // instances, names or nets to find.
    design(DesignCommand::MoveSelection).access('V'),
    design(DesignCommand::StretchSelection).access('H'),
    MenuEntry::Only(
        MenuContext::NotSymbolOrSourceView,
        &[
            design(DesignCommand::ArraySelection).access('Y'),
            design(DesignCommand::ReplaceInstance).access('S'),
            design(DesignCommand::SwapToRSpiceSymbols).access('W'),
            design(DesignCommand::SelectionBulkEdit).access('B'),
            Separator,
            design(DesignCommand::RenameSelection).access('M'),
            design(DesignCommand::ObjectProperties).access('O'),
            Separator,
            workbench(WorkbenchCommand::FindInDesign).access('F'),
            design(DesignCommand::FindReplace).access('I'),
            design(DesignCommand::FindNext).access('X'),
            design(DesignCommand::FindPrevious),
        ],
    ),
];

/// Every object of one kind on the active sheet, in place of the selection.
const SELECT_MENU: &[MenuEntry] = &[
    design_as(
        DesignCommand::SelectOfKind(SchematicObjectKind::Instances),
        "Instances",
    )
    .access('I'),
    design_as(
        DesignCommand::SelectOfKind(SchematicObjectKind::Wires),
        "Wires",
    )
    .access('W'),
    design_as(
        DesignCommand::SelectOfKind(SchematicObjectKind::NetLabels),
        "Net labels",
    )
    .access('N'),
    design_as(
        DesignCommand::SelectOfKind(SchematicObjectKind::Pins),
        "Pins",
    )
    .access('P'),
    design_as(
        DesignCommand::SelectOfKind(SchematicObjectKind::Text),
        "Text",
    )
    .access('T'),
    design_as(
        DesignCommand::SelectOfKind(SchematicObjectKind::Shapes),
        "Shapes",
    )
    .access('S'),
];

/// The kinds a click, a box and Select all may take, each ticked while it
/// can be: the schematic's selection filter.
const SELECTION_FILTER_MENU: &[MenuEntry] = &[
    design_as(
        DesignCommand::SelectionFilter(SelectionFilterKind::PartsAndPins),
        "Parts and pins",
    )
    .access('P'),
    design_as(
        DesignCommand::SelectionFilter(SelectionFilterKind::WiresAndBuses),
        "Wires and buses",
    )
    .access('W'),
    design_as(
        DesignCommand::SelectionFilter(SelectionFilterKind::NetLabels),
        "Net labels",
    )
    .access('L'),
    design_as(
        DesignCommand::SelectionFilter(SelectionFilterKind::NotesShapesAndProbes),
        "Notes, shapes and probes",
    )
    .access('N'),
];

/// View: how near, what is drawn over the drawing, which panels stand
/// around it, and how much of the screen it takes.
const VIEW_MENU: &[MenuEntry] = &[
    workbench(WorkbenchCommand::ZoomIn).access('I'),
    workbench(WorkbenchCommand::ZoomOut).access('O'),
    workbench(WorkbenchCommand::ZoomOneToOne).access('Z'),
    // A symbol has no sheet: its Fit frames the symbol.
    MenuEntry::Only(
        MenuContext::NotSymbolOrSourceView,
        &[
            workbench(WorkbenchCommand::ZoomFit).access('S'),
            design(DesignCommand::FitSchematicContent).access('F'),
        ],
    ),
    MenuEntry::Only(
        MenuContext::SymbolView,
        &[workbench_as(WorkbenchCommand::ZoomFit, "Fit").access('F')],
    ),
    workbench(WorkbenchCommand::ZoomToSelection).access('T'),
    workbench(WorkbenchCommand::ZoomBox).access('B'),
    workbench(WorkbenchCommand::ZoomPrevious).access('V'),
    results(ResultsCommand::ZoomNext).access('X'),
    Separator,
    MenuEntry::submenu("Grid", GRID_MENU).access('G'),
    // What a schematic letters and marks; a symbol draws only itself.
    MenuEntry::Only(
        MenuContext::NotSymbolOrSourceView,
        &[design(DesignCommand::VisibilityOptions).access('D')],
    ),
    Separator,
    command_as(ShellCommand::ToggleNavigator, "Navigator").access('N'),
    command_as(ShellCommand::ToggleInspector, "Inspector").access('E'),
    command_as(ShellCommand::ToggleConsole, "Console").access('C'),
    results(ResultsCommand::ShowPlot).access('H'),
    command_as(ShellCommand::OpenProblems, "Problems").access('P'),
    Separator,
    MenuEntry::submenu("Project", PROJECT_PAGES_MENU).access('J'),
    Separator,
    // Folding and word wrap, offered while a source editor is the document
    // on screen.
    MenuEntry::Only(MenuContext::SourceEditor, SOURCE_VIEW_ROWS),
    command_as(ShellCommand::ToggleFullScreen, "Full screen").access('U'),
];

/// The Project workspace's pages, in the order of its tabs and under their
/// names.
const PROJECT_PAGES_MENU: &[MenuEntry] = &[
    project(ProjectCommand::Page(ProjectPage::Overview)).access('O'),
    project(ProjectCommand::Page(ProjectPage::Library)).access('L'),
    project(ProjectCommand::Page(ProjectPage::Configuration)).access('C'),
    project(ProjectCommand::Page(ProjectPage::Dependencies)).access('D'),
];

/// The grid's styles, one of which is drawn; G steps through them. A
/// symbol draws the same grid; its snap and pitch, finest first as the
/// schematic lists its grids, stand where a schematic's dialog does.
const GRID_MENU: &[MenuEntry] = &[
    MenuEntry::radio(DesignCommand::GridDots.key(), "Dots").access('D'),
    MenuEntry::radio(DesignCommand::GridLines.key(), "Lines").access('L'),
    MenuEntry::radio(DesignCommand::GridOff.key(), "Off").access('O'),
    Separator,
    MenuEntry::Only(
        MenuContext::NotSymbolOrSourceView,
        &[MenuEntry::command_as(
            DesignCommand::GridSnapRouting.key(),
            "Grid, snap and routing\u{2026}",
        )
        .access('G')],
    ),
    MenuEntry::Only(
        MenuContext::SymbolView,
        &[
            design(DesignCommand::SymbolSnapToGrid).access('S'),
            Separator,
            symbol_grid(SymbolGridSpacing::One).access('0'),
            symbol_grid(SymbolGridSpacing::Two).access('5'),
            symbol_grid(SymbolGridSpacing::Five).access('1'),
            symbol_grid(SymbolGridSpacing::Ten).access('2'),
        ],
    ),
];

/// The symbol grid's pitch `spacing`, one of a group of which one is on.
const fn symbol_grid(spacing: SymbolGridSpacing) -> MenuEntry {
    MenuEntry::radio(
        DesignCommand::SymbolGridSpacing(spacing).key(),
        spacing.label(),
    )
}

/// Design: move through the hierarchy, place, arrange and lay out sheets,
/// manage the design, then check it. A symbol view places its own shapes.
/// A Verilog-A view has none of a drawing's rows: it compiles, opens its
/// symbol, places its device in a schematic and formats its source, then
/// checks the design.
const DESIGN_MENU: &[MenuEntry] = &[
    MenuEntry::Only(
        MenuContext::VerilogAView,
        &[
            code(SourceCommand::CompileVerilogA).access('M'),
            code(SourceCommand::CancelVerilogACompile).access('V'),
            code(SourceCommand::VerilogAOpenSymbol).access('O'),
            code(SourceCommand::VerilogAPlace).access('P'),
            code(SourceCommand::VerilogABuildSettings).access('B'),
            code(SourceCommand::FormatDocument).access('F'),
            Separator,
        ],
    ),
    // A symbol has no hierarchy below it and places no instances, so it
    // has none to descend into, make or bring up to date.
    MenuEntry::Only(
        MenuContext::NotSymbolOrSourceView,
        &[
            design(DesignCommand::DescendHierarchyDirect).access('D'),
            design(DesignCommand::DescendHierarchy).access('W'),
            design(DesignCommand::AscendHierarchy).access('U'),
            design(DesignCommand::EditSymbolInPlace).access('E'),
            design(DesignCommand::CreateHierarchy).access('H'),
            project(ProjectCommand::CreateSymbol).access('F'),
            // No letter of "Symbol for subcircuit" is left on this menu.
            design(DesignCommand::SymbolForSubcircuit),
            // No letter of "Update all instances" is left on this menu.
            design(DesignCommand::UpdateAllInstanceInterfaces),
        ],
    ),
    // Inside a symbol edited in place, the way back out stands where the
    // way in did, on the same letter; a symbol in its own view has none.
    MenuEntry::Only(
        MenuContext::SymbolView,
        &[MenuEntry::offered(
            DesignCommand::ExitSymbolInPlace.key(),
            "Return to parent schematic",
        )
        .access('E')],
    ),
    Separator,
    MenuEntry::Only(
        MenuContext::NotSymbolOrSourceView,
        &[MenuEntry::submenu("Place", PLACE_MENU).access('P')],
    ),
    MenuEntry::Only(
        MenuContext::SymbolView,
        &[MenuEntry::submenu("Place", SYMBOL_PLACE_MENU).access('P')],
    ),
    MenuEntry::Only(
        MenuContext::NotVerilogAView,
        &[MenuEntry::submenu("Arrange", ARRANGE_MENU).access('A')],
    ),
    // A symbol has no sheets and no standard values. No letter is left on
    // this menu that "Standard values" holds.
    MenuEntry::Only(
        MenuContext::NotSymbolOrSourceView,
        &[
            MenuEntry::submenu("Standard values", STANDARD_VALUES_MENU),
            MenuEntry::submenu("Sheet", SHEET_MENU).access('S'),
        ],
    ),
    Separator,
    // A cell's parameters are shared by its symbol and schematic.
    MenuEntry::Only(
        MenuContext::NotVerilogAView,
        &[design(DesignCommand::CellParameters).access('M')],
    ),
    // A symbol has no parts to number and no nets.
    MenuEntry::Only(
        MenuContext::NotSymbolOrSourceView,
        &[
            design(DesignCommand::RenumberParts).access('N'),
            design(DesignCommand::CleanUpSchematic).access('C'),
            design(DesignCommand::HighlightNet).access('T'),
        ],
    ),
    Separator,
    // The design checks, narrowest first: the drawing in front of the
    // reader, then the whole design.
    MenuEntry::Only(
        MenuContext::NotVerilogAView,
        &[design(DesignCommand::CheckCellview).access('L')],
    ),
    design(DesignCommand::CheckDesign).access('K'),
    MenuEntry::submenu("Violations", VIOLATIONS_MENU).access('I'),
    design(DesignCommand::RuleSetup).access('G'),
];

/// What a schematic places: the tools, then a part of each kind the
/// one-key placements put down. SPICE directive goes without an access key:
/// an earlier row holds each of its letters.
const PLACE_MENU: &[MenuEntry] = &[
    MenuEntry::command_as(DesignCommand::PlaceInstance.key(), "Instance\u{2026}").access('I'),
    MenuEntry::command_as(DesignCommand::PlaceWire.key(), "Wire").access('W'),
    MenuEntry::command_as(DesignCommand::PlaceBus.key(), "Bus").access('B'),
    MenuEntry::command_as(DesignCommand::PlaceBusTap.key(), "Bus tap").access('T'),
    MenuEntry::command_as(DesignCommand::PlaceLabel.key(), "Net label").access('L'),
    MenuEntry::command_as(
        DesignCommand::PlaceOffSheetConnector.key(),
        "Off-sheet connector",
    )
    .access('O'),
    MenuEntry::command_as(DesignCommand::PlacePin.key(), "Pins\u{2026}").access('P'),
    MenuEntry::command_as(DesignCommand::PlaceJunction.key(), "Junction").access('J'),
    MenuEntry::command_as(DesignCommand::PlaceNoConnect.key(), "No-connect").access('E'),
    MenuEntry::command_as(DesignCommand::PlaceText.key(), "Text or note\u{2026}").access('N'),
    MenuEntry::command_as(
        DesignCommand::PlaceSpiceDirective.key(),
        "SPICE directive\u{2026}",
    ),
    MenuEntry::submenu("Shape", SHAPE_MENU).access('S'),
    Separator,
    MenuEntry::command_as(DesignCommand::PlaceResistor.key(), "Resistor").access('R'),
    MenuEntry::command_as(DesignCommand::PlaceCapacitor.key(), "Capacitor").access('A'),
    MenuEntry::command_as(DesignCommand::PlaceInductor.key(), "Inductor").access('U'),
    MenuEntry::command_as(DesignCommand::PlaceDiode.key(), "Diode").access('D'),
    MenuEntry::command_as(DesignCommand::PlaceVoltageSource.key(), "Voltage source").access('V'),
    MenuEntry::command_as(DesignCommand::PlaceCurrentSource.key(), "Current source").access('C'),
    MenuEntry::command_as(DesignCommand::PlaceGround.key(), "Ground").access('G'),
];

/// The documentation shapes, each a tool that draws its shape by a drag.
const SHAPE_MENU: &[MenuEntry] = &[
    MenuEntry::command_as(DesignCommand::PlaceRectangle.key(), "Rectangle").access('R'),
    MenuEntry::command_as(DesignCommand::PlaceLine.key(), "Line").access('L'),
    MenuEntry::command_as(DesignCommand::PlacePolygon.key(), "Polygon").access('P'),
    MenuEntry::command_as(DesignCommand::PlaceArc.key(), "Arc").access('A'),
];

/// What a symbol view places: its drawing tools, then its pins from the
/// interface contract, and the contract's pins from it.
const SYMBOL_PLACE_MENU: &[MenuEntry] = &[
    design_as(DesignCommand::SymbolPinTool, "Pin").access('P'),
    design_as(DesignCommand::SymbolPolylineTool, "Line").access('L'),
    design_as(DesignCommand::SymbolRectangleTool, "Rectangle").access('R'),
    design_as(DesignCommand::SymbolCircleTool, "Circle").access('C'),
    design_as(DesignCommand::SymbolArcTool, "Arc").access('A'),
    design_as(DesignCommand::SymbolPolygonTool, "Polygon").access('G'),
    design_as(DesignCommand::SymbolTextTool, "Text").access('T'),
    Separator,
    design(DesignCommand::SymbolUpdatePinsFromContract).access('U'),
    design(DesignCommand::SymbolCreateSchematicPins).access('S'),
];

/// The sheets of the active drawing: navigate, then add and remove, then
/// the sheet's own setup in the order it is done.
const SHEET_MENU: &[MenuEntry] = &[
    sheets(SheetsCommand::PreviousSheet).access('P'),
    sheets(SheetsCommand::NextSheet).access('N'),
    sheets(SheetsCommand::NewSheet).access('E'),
    sheets(SheetsCommand::DuplicateSheet).access('U'),
    MenuEntry::command_as(SheetsCommand::DeleteSheet.key(), "Delete\u{2026}").access('D'),
    Separator,
    sheets(SheetsCommand::SheetProperties).access('S'),
    sheets(SheetsCommand::SheetDefaults).access('H'),
];

/// The findings the checks left: step through them, or clear them.
const VIOLATIONS_MENU: &[MenuEntry] = &[
    design(DesignCommand::NextViolation).access('N'),
    design(DesignCommand::PreviousViolation).access('P'),
    Separator,
    design(DesignCommand::ClearChecks).access('C'),
];

/// The Design menu's Arrange submenu, group by group: turn and flip, line
/// up, space out, put back on the grid.
const ARRANGE_MENU: &[MenuEntry] = &[
    design(DesignCommand::RotateSelection).access('R'),
    design(DesignCommand::RotateSelectionCounterClockwise).access('C'),
    design(DesignCommand::MirrorSelectionHorizontal).access('V'),
    design(DesignCommand::MirrorSelectionVertical).access('M'),
    Separator,
    design(DesignCommand::AlignSelectionLeft).access('L'),
    design(DesignCommand::AlignSelectionCenter).access('H'),
    design(DesignCommand::AlignSelectionRight).access('A'),
    design(DesignCommand::AlignSelectionTop).access('T'),
    design(DesignCommand::AlignSelectionMiddle).access('G'),
    design(DesignCommand::AlignSelectionBottom).access('B'),
    Separator,
    design(DesignCommand::DistributeSelectionHorizontal).access('D'),
    design(DesignCommand::DistributeSelectionVertical).access('E'),
    Separator,
    design(DesignCommand::SnapSelectionToGrid).access('S'),
    // A symbol has no wires, and its labels stand where they were drawn.
    MenuEntry::Only(
        MenuContext::NotSymbolOrSourceView,
        &[
            design(DesignCommand::JoinCollinearWires).access('J'),
            design(DesignCommand::AlignMatchingPins).access('I'),
            design(DesignCommand::ArrangeNetLabels).access('N'),
            design(DesignCommand::ResetLabelPosition).access('P'),
        ],
    ),
];

/// Snap the selected values to the project's preferred-number series, and
/// choose the series; the value fields' arrow keys step along the same one.
const STANDARD_VALUES_MENU: &[MenuEntry] = &[
    design(DesignCommand::SnapToStandardValue).access('S'),
    Separator,
    MenuEntry::radio(
        DesignCommand::SetStandardValueSeries(rspice_vocabulary::quantity::ESeries::E6).key(),
        "E6",
    )
    .access('6'),
    MenuEntry::radio(
        DesignCommand::SetStandardValueSeries(rspice_vocabulary::quantity::ESeries::E12).key(),
        "E12",
    )
    .access('1'),
    MenuEntry::radio(
        DesignCommand::SetStandardValueSeries(rspice_vocabulary::quantity::ESeries::E24).key(),
        "E24",
    )
    .access('4'),
    MenuEntry::radio(
        DesignCommand::SetStandardValueSeries(rspice_vocabulary::quantity::ESeries::E48).key(),
        "E48",
    )
    .access('8'),
    MenuEntry::radio(
        DesignCommand::SetStandardValueSeries(rspice_vocabulary::quantity::ESeries::E96).key(),
        "E96",
    )
    .access('9'),
    MenuEntry::radio(
        DesignCommand::SetStandardValueSeries(rspice_vocabulary::quantity::ESeries::E192).key(),
        "E192",
    )
    .access('2'),
];

/// Simulate: choose and fill the active plan, set it up, check and run it,
/// then read the operating point back onto the schematic. Beside a source
/// editor it also shows the deck Run runs, builds the generated netlist
/// again and compares it with an earlier build.
const SIMULATE_MENU: &[MenuEntry] = &[
    // Every row acts on the open test, which the navigator's tests list
    // picks.
    simulate(SimulateCommand::NewTest).access('N'),
    simulate(SimulateCommand::CompareTest).access('M'),
    simulate(SimulateCommand::ExportSetup).access('X'),
    simulate(SimulateCommand::ImportSetup).access('I'),
    Separator,
    simulate(SimulateCommand::AddAnalysis).access('A'),
    Separator,
    MenuEntry::submenu("Setup", SETUP_MENU).access('U'),
    MenuEntry::submenu("Stimulus Library", STIMULUS_LIBRARY_MENU).access('L'),
    Separator,
    simulate(SimulateCommand::Check).access('C'),
    simulate(SimulateCommand::Run).access('R'),
    simulate(SimulateCommand::RunEnabledTests).access('E'),
    simulate(SimulateCommand::Stop).access('S'),
    code(SourceCommand::GenerateNetlist).access('G'),
    MenuEntry::Only(
        MenuContext::SourceEditor,
        &[
            code(SourceCommand::ShowRunDeck).access('W'),
            code(SourceCommand::RebuildNetlist).access('B'),
            MenuEntry::command_as(
                SourceCommand::CompareGeneratedRevisions.key(),
                "Compare netlist with earlier build\u{2026}",
            )
            .access('H'),
        ],
    ),
    Separator,
    design(DesignCommand::PlaceProbe).access('P'),
    design(DesignCommand::AnnotateOperatingPoint).access('D'),
    design(DesignCommand::AnnotateTransientVoltages).access('T'),
    MenuEntry::command_as(
        ResultsCommand::ResultViewer(
            rspice_app_results::workbench::documents::result_document::ResultViewer::Op,
        )
        .key(),
        "Operating-point table",
    )
    .access('O'),
];

/// Simulate's pages in the order a test is authored, then the configuration
/// sets the test draws on from outside it.
const SETUP_MENU: &[MenuEntry] = &[
    simulate(SimulateCommand::Page(SimulationPage::Analyses)).access('A'),
    simulate(SimulateCommand::Page(SimulationPage::Excitations)).access('T'),
    simulate(SimulateCommand::Page(SimulationPage::Variables)).access('V'),
    simulate(SimulateCommand::Page(SimulationPage::Outputs)).access('O'),
    simulate(SimulateCommand::Page(SimulationPage::RunSet)).access('R'),
    simulate(SimulateCommand::Page(SimulationPage::MonteCarlo)).access('E'),
    simulate(SimulateCommand::Page(SimulationPage::Optimization)).access('I'),
    simulate(SimulateCommand::Page(SimulationPage::Models)).access('M'),
    simulate(SimulateCommand::Page(SimulationPage::ConnectRules)).access('N'),
    simulate(SimulateCommand::Page(SimulationPage::Solver)).access('P'),
    Separator,
    command(ShellCommand::ConfigurationSets).access('C'),
];

/// The Stimulus Library: the way in, then its verbs on the project's
/// stimuli, then the verbs on the sources selected on the schematic, then
/// the ways stimuli come and go between projects. Each verb opens the
/// library when it acts there, so every row works from anywhere. It sits
/// beside Setup rather than inside it, so the library is never read as
/// Setup's Stimuli page.
const STIMULUS_LIBRARY_MENU: &[MenuEntry] = &[
    command_as(
        ShellCommand::OpenWorkspace(Workspace::Stimulus),
        "Open Stimulus Library",
    )
    .access('O'),
    Separator,
    design(DesignCommand::NewStimulusDefinition).access('N'),
    design(DesignCommand::DuplicateStimulusDefinition).access('U'),
    design(DesignCommand::DeleteStimulusDefinition).access('D'),
    design(DesignCommand::PlaceSourceFromDefinition).access('P'),
    Separator,
    design(DesignCommand::UseStimulusOnSource).access('S'),
    design(DesignCommand::OpenSourceStimulus).access('L'),
    design(DesignCommand::MakeSourceLocalCopy).access('M'),
    design(DesignCommand::SaveSourceAsStimulus).access('V'),
    Separator,
    design(DesignCommand::ImportStimuli).access('I'),
    design(DesignCommand::ExportStimuli).access('X'),
    design(DesignCommand::CopyStimuliFromProject).access('C'),
];

/// Results: where results are read, what is built from them, then what is
/// done on the plot in front, then the run history. Every Results command
/// has a row here or in File (import, export) or Window (the split), each
/// with its key but Open result document, every letter of which an earlier
/// row holds.
const RESULTS_MENU: &[MenuEntry] = &[
    results(ResultsCommand::DatasetManifestBrowser).access('B'),
    MenuEntry::command_as(viewer(ResultViewer::Waves), "Waveforms").access('W'),
    MenuEntry::submenu("View as", VIEW_AS_MENU).access('V'),
    Separator,
    results(ResultsCommand::CreateResultDocument).access('N'),
    results(ResultsCommand::OpenResultDocument),
    results(ResultsCommand::SaveViewAsDocument).access('S'),
    MenuEntry::submenu("Document", DOCUMENT_MENU).access('T'),
    results(ResultsCommand::AddVisualizationPane).access('A'),
    results(ResultsCommand::CompareResultDatasets).access('D'),
    results(ResultsCommand::MeasurementLibrary).access('M'),
    results(ResultsCommand::FamilySlicing).access('F'),
    Separator,
    MenuEntry::submenu("Cursors", CURSORS_MENU).access('U'),
    MenuEntry::submenu("Markers and notes", MARKERS_MENU).access('K'),
    MenuEntry::submenu("Overlay previous runs", OVERLAY_MENU).access('O'),
    results(ResultsCommand::FitYToVisibleX).access('Y'),
    results(ResultsCommand::OneAxisZoom(OneAxisZoom::X)).access('X'),
    results(ResultsCommand::OneAxisZoom(OneAxisZoom::Y)).access('Z'),
    results(ResultsCommand::PlotAgainst).access('G'),
    results(ResultsCommand::ToggleMinorGrid).access('I'),
    results(ResultsCommand::VisualizationDocumentProperties).access('P'),
    results(ResultsCommand::WaveformCalculator).access('C'),
    MenuEntry::submenu("Selected trace", TRACE_MENU).access('L'),
    Separator,
    MenuEntry::submenu("History", HISTORY_MENU).access('H'),
];

/// The saved result document shown: its name, a copy of it, and deleting
/// it, each a step Undo takes back.
const DOCUMENT_MENU: &[MenuEntry] = &[
    results(ResultsCommand::RenameDocument).access('R'),
    results(ResultsCommand::DuplicateDocument).access('D'),
    results(ResultsCommand::DeleteDocument).access('L'),
];

/// What is taken from the trace selected on the plot or in the browser.
const TRACE_MENU: &[MenuEntry] = &[
    MenuEntry::command_as(
        ResultsCommand::SendTraceToCalculator.key(),
        "Send to calculator",
    )
    .access('C'),
    MenuEntry::command_as(ResultsCommand::TraceSpectrum.key(), "Spectrum").access('S'),
    MenuEntry::command_as(
        ResultsCommand::SaveTraceAsStimulus.key(),
        "Save as stimulus",
    )
    .access('A'),
];

/// How many runs of the shown run's plan just before it are drawn behind
/// it, thinner: one of them is on.
const OVERLAY_MENU: &[MenuEntry] = &[
    MenuEntry::radio(ResultsCommand::OverlayPrevious(0).key(), "None").access('N'),
    MenuEntry::radio(ResultsCommand::OverlayPrevious(1).key(), "The previous run").access('P'),
    MenuEntry::radio(
        ResultsCommand::OverlayPrevious(2).key(),
        "The previous 2 runs",
    )
    .access('2'),
    MenuEntry::radio(
        ResultsCommand::OverlayPrevious(3).key(),
        "The previous 3 runs",
    )
    .access('3'),
];

/// The A and B cursors: arming them, which one the keys move, where they
/// go, and placing them where the pointer stands.
const CURSORS_MENU: &[MenuEntry] = &[
    results(ResultsCommand::ToggleCursorTool).access('A'),
    results(ResultsCommand::SwitchSteppingCursor).access('S'),
    results(ResultsCommand::ToggleLinkedCursors).access('B'),
    Separator,
    results(ResultsCommand::CursorToNextSample).access('N'),
    results(ResultsCommand::CursorToPreviousSample).access('V'),
    results(ResultsCommand::CursorToNextPeak).access('K'),
    results(ResultsCommand::CursorToPreviousPeak).access('P'),
    results(ResultsCommand::CursorToNextCrossing).access('G'),
    results(ResultsCommand::CursorToPreviousCrossing).access('I'),
    results(ResultsCommand::CursorToMaximum).access('M'),
    results(ResultsCommand::CursorToMinimum).access('U'),
    results(ResultsCommand::CursorToNextDifference).access('D'),
    results(ResultsCommand::CursorToPreviousDifference).access('F'),
    Separator,
    results(ResultsCommand::AtPointer(AtPointer::CursorA)).access('C'),
    results(ResultsCommand::AtPointer(AtPointer::CursorB)).access('R'),
    results(ResultsCommand::AtPointer(AtPointer::HorizontalCursor)).access('H'),
];

/// What is placed on a curve or the data where the pointer stands, or at
/// cursor A: a marker of each kind and a note, and the properties of the
/// marker nearest the pointer.
const MARKERS_MENU: &[MenuEntry] = &[
    results(ResultsCommand::AtPointer(AtPointer::VerticalMarker)).access('V'),
    results(ResultsCommand::AtPointer(AtPointer::PointMarker)).access('P'),
    results(ResultsCommand::AtPointer(AtPointer::DeltaMarker)).access('D'),
    results(ResultsCommand::MarkerAtCursor).access('C'),
    Separator,
    results(ResultsCommand::AtPointer(AtPointer::Properties)).access('R'),
    Separator,
    results(ResultsCommand::AtPointer(AtPointer::Note)).access('N'),
];

/// The run shown and the history it is one of: where it came from, and
/// the runs deleted or cleared from it.
const HISTORY_MENU: &[MenuEntry] = &[
    results(ResultsCommand::NewerRun).access('N'),
    results(ResultsCommand::OlderRun).access('D'),
    Separator,
    results(ResultsCommand::OpenRunInResults).access('O'),
    results(ResultsCommand::OpenProducingPlan).access('P'),
    results(ResultsCommand::OpenTaskDeck).access('I'),
    results(ResultsCommand::RevealProducerLog).access('L'),
    Separator,
    results(ResultsCommand::RestoreDeletedRuns).access('R'),
    results(ResultsCommand::ClearResults).access('C'),
];

/// The key of the command that opens `viewer`.
const fn viewer(viewer: ResultViewer) -> CommandKey {
    ResultsCommand::ResultViewer(viewer).key()
}

/// The other viewers the selected result can be read in, each offered only
/// while it fits that result. The operating-point table is Simulate's.
/// Floquet goes without an access key: an earlier row holds each of its
/// letters.
const VIEW_AS_MENU: &[MenuEntry] = &[
    MenuEntry::offered(viewer(ResultViewer::DcSweep), "DC sweep").access('D'),
    MenuEntry::offered(viewer(ResultViewer::Bode), "Bode").access('B'),
    MenuEntry::offered(viewer(ResultViewer::Nyquist), "Nyquist").access('Q'),
    MenuEntry::offered(viewer(ResultViewer::SParameters), "S-parameters").access('T'),
    MenuEntry::offered(viewer(ResultViewer::Smith), "Smith chart").access('S'),
    MenuEntry::offered(viewer(ResultViewer::Polar), "Polar response").access('R'),
    MenuEntry::offered(viewer(ResultViewer::PoleZero), "Pole-zero").access('Z'),
    MenuEntry::offered(viewer(ResultViewer::Floquet), "Floquet"),
    MenuEntry::offered(viewer(ResultViewer::TransferFunction), "Transfer function").access('U'),
    MenuEntry::offered(viewer(ResultViewer::NetworkMatrix), "Network matrix").access('K'),
    MenuEntry::offered(viewer(ResultViewer::Fft), "FFT").access('F'),
    MenuEntry::offered(
        viewer(ResultViewer::HarmonicBalance),
        "Harmonic balance tones",
    )
    .access('H'),
    MenuEntry::offered(viewer(ResultViewer::PhaseNoise), "Phase noise").access('P'),
    MenuEntry::offered(viewer(ResultViewer::NoiseContrib), "Noise contribution").access('N'),
    MenuEntry::offered(
        viewer(ResultViewer::Contribution),
        "Sensitivity contribution",
    )
    .access('I'),
    MenuEntry::offered(viewer(ResultViewer::Eye), "Eye diagram").access('Y'),
    MenuEntry::offered(viewer(ResultViewer::Hist), "Histogram").access('G'),
    MenuEntry::offered(viewer(ResultViewer::Scatter), "Correlation scatter").access('C'),
    MenuEntry::offered(viewer(ResultViewer::BoxViolin), "Box and violin").access('V'),
    MenuEntry::offered(viewer(ResultViewer::Events), "Event history").access('E'),
    MenuEntry::offered(viewer(ResultViewer::Optimization), "Optimization").access('O'),
    MenuEntry::offered(viewer(ResultViewer::Sweep), "Sweep").access('W'),
    MenuEntry::offered(viewer(ResultViewer::Table), "Sample table").access('L'),
];

/// Verify: its views in the order its navigator lists them.
const VERIFY_MENU: &[MenuEntry] = &[
    simulate(SimulateCommand::Verify(VerificationPage::Specifications)).access('S'),
    simulate(SimulateCommand::Verify(VerificationPage::Corners)).access('C'),
    simulate(SimulateCommand::Verify(VerificationPage::MonteCarlo)).access('M'),
    simulate(SimulateCommand::Verify(VerificationPage::Checks)).access('K'),
    simulate(SimulateCommand::Verify(VerificationPage::Reference)).access('R'),
];

/// Tools: the models a design draws on, the part and the model file in hand
/// there, then the netlist.
const TOOLS_MENU: &[MenuEntry] = &[
    command_as(ShellCommand::OpenWorkspace(Workspace::Models), "Models").access('O'),
    models(ModelsCommand::FindPart).access('F'),
    models(ModelsCommand::PlacePart).access('P'),
    models(ModelsCommand::ReplaceModel).access('R'),
    models(ModelsCommand::UpdatePart).access('U'),
    models(ModelsCommand::ModelNew).access('W'),
    models(ModelsCommand::ModelEditor).access('E'),
    models(ModelsCommand::ModelCreateProjectCopy).access('C'),
    models(ModelsCommand::ModelSaveRevision).access('S'),
    MenuEntry::submenu("Model file", MODEL_FILE_MENU).access('M'),
    Separator,
    command_as(ShellCommand::OpenWorkspace(Workspace::Netlist), "Netlist").access('N'),
];

/// What is done to the model file chosen in the Models workspace.
const MODEL_FILE_MENU: &[MenuEntry] = &[
    MenuEntry::command_as(ModelsCommand::LocateModelFile.key(), "Locate\u{2026}").access('L'),
    MenuEntry::command_as(ModelsCommand::ReloadModelFile.key(), "Reload").access('R'),
    MenuEntry::command_as(
        ModelsCommand::CopyModelFileIntoProject.key(),
        "Copy into project",
    )
    .access('C'),
    MenuEntry::command_as(ModelsCommand::RemoveModelFile.key(), "Remove\u{2026}").access('M'),
];

/// Window: the application's windows and the document in front, the
/// workspaces and the documents in turn, then how the panels are laid out.
const WINDOW_MENU: &[MenuEntry] = &[
    // A macOS Window menu begins with the window itself.
    MenuEntry::Only(
        MenuContext::MacApplication,
        &[
            command(ShellCommand::MinimizeWindow),
            command(ShellCommand::ZoomWindow),
            Separator,
        ],
    ),
    // Windows beside the main one are a desktop application's: the browser
    // and a tablet show one window, so they open, gather and recover none.
    MenuEntry::Only(
        MenuContext::DesktopApplication,
        &[
            command(ShellCommand::NewApplicationWindow).access('N'),
            MenuEntry::submenu("Move document to", MOVE_DOCUMENT_MENU).access('T'),
            command(ShellCommand::ReattachDocument).access('R'),
            command(ShellCommand::ConsolidateWindows).access('M'),
            command(ShellCommand::MonitorRecovery).access('O'),
            command(ShellCommand::PopOutPlot).access('U'),
            command(ShellCommand::DockPlot).access('K'),
        ],
    ),
    Separator,
    MenuEntry::submenu("Workspace", WORKSPACE_MENU).access('W'),
    command(ShellCommand::PreviousDocument).access('P'),
    command(ShellCommand::NextDocument).access('D'),
    command(ShellCommand::PreviousPane).access('V'),
    command(ShellCommand::NextPane).access('X'),
    Separator,
    MenuEntry::submenu("Layout", LAYOUT_MENU).access('L'),
];

/// Where the document in front goes: a window of its own, or one of the
/// windows already open, chosen in the dialog.
const MOVE_DOCUMENT_MENU: &[MenuEntry] = &[
    command_as(ShellCommand::DetachDocument, "New window\u{2026}").access('N'),
    command_as(ShellCommand::MoveDocumentToWindow, "Another window\u{2026}").access('A'),
];

/// The eight workspaces in the order of the rail and of their keys, Alt+1
/// to Alt+8.
const WORKSPACE_MENU: &[MenuEntry] = &[
    command_as(ShellCommand::OpenWorkspace(Workspace::Project), "Project").access('P'),
    command_as(ShellCommand::OpenWorkspace(Workspace::Design), "Design").access('D'),
    command_as(ShellCommand::OpenWorkspace(Workspace::Simulate), "Simulate").access('S'),
    command_as(
        ShellCommand::OpenWorkspace(Workspace::Stimulus),
        "Stimulus Library",
    )
    .access('L'),
    command_as(ShellCommand::OpenWorkspace(Workspace::Results), "Results").access('R'),
    command_as(ShellCommand::OpenWorkspace(Workspace::Verify), "Verify").access('V'),
    command_as(ShellCommand::OpenWorkspace(Workspace::Models), "Models").access('M'),
    command_as(ShellCommand::OpenWorkspace(Workspace::Netlist), "Netlist").access('N'),
];

/// The saved panel layouts, chosen in their dialog, and the way back to
/// the workspace's own.
const LAYOUT_MENU: &[MenuEntry] = &[
    MenuEntry::command_as(
        SettingsCommand::WorkspaceLayouts.key(),
        "Saved layouts\u{2026}",
    )
    .access('S'),
    command(ShellCommand::ResetLayout).access('R'),
];

/// Help: reading about RSpice and learning it from examples, getting help
/// with a problem and updates, then the legal texts and the version.
const HELP_MENU: &[MenuEntry] = &[
    command(ShellCommand::HelpCenter).access('H'),
    command(ShellCommand::KeyboardShortcuts).access('K'),
    command(ShellCommand::Examples).access('E'),
    command(ShellCommand::ReleaseNotes).access('N'),
    Separator,
    command(ShellCommand::SystemDiagnostics).access('R'),
    // On macOS the RSpice menu checks for updates.
    MenuEntry::Only(
        MenuContext::UpdatesInHelpMenu,
        &[cloud(CloudCommand::CheckForUpdates).access('C')],
    ),
    Separator,
    command(ShellCommand::LegalPrivacy).access('P'),
    // On macOS, About is the RSpice menu's.
    MenuEntry::Only(
        MenuContext::NoApplicationMenu,
        &[command(ShellCommand::About).access('A')],
    ),
];

/// The RSpice menu the brand opens at the bar's left on the macOS desktop:
/// the application itself and its updates, its settings, and quitting it.
pub(in crate::workbench) const APPLICATION_MENU: &[MenuEntry] = &[
    command(ShellCommand::About),
    cloud(CloudCommand::CheckForUpdates),
    Separator,
    MenuEntry::command_as(SettingsCommand::Preferences.key(), "Settings\u{2026}"),
    Separator,
    command_as(ShellCommand::Exit, "Quit RSpice"),
];

/// What the compact layout's Menu button holds: every application menu,
/// in the bar's order, as a submenu.
pub(in crate::workbench) const COMPACT_MENU: &[MenuEntry] = &[
    compact_submenu(ApplicationMenu::File),
    compact_submenu(ApplicationMenu::Edit),
    compact_submenu(ApplicationMenu::View),
    compact_submenu(ApplicationMenu::Design),
    compact_submenu(ApplicationMenu::Simulate),
    compact_submenu(ApplicationMenu::Results),
    compact_submenu(ApplicationMenu::Verify),
    compact_submenu(ApplicationMenu::Tools),
    compact_submenu(ApplicationMenu::Window),
    compact_submenu(ApplicationMenu::Help),
];

const fn compact_submenu(menu: ApplicationMenu) -> MenuEntry {
    MenuEntry::submenu(menu.label(), application_menu_entries(menu)).access(menu.access_key())
}

/// The icon a menu row shows: the one the command's toolbar button wears
/// (`chrome/toolbar.rs`), for a command that has a button. A command with
/// no button shows none, so an icon in a menu always marks the toolbar's
/// twin. The column stays for the rows that carry a check mark, which is why
/// the check buttons' own glyph is the one no row wears: Check cellview,
/// Check design, Check and netlist and Validate would read as switched on.
pub(in crate::workbench) fn command_icon(command: WorkbenchCommand) -> Option<WorkbenchIcon> {
    let icon = match command {
        WorkbenchCommand::Duplicate => WorkbenchIcon::Copy,
        WorkbenchCommand::Delete => WorkbenchIcon::Trash,
        WorkbenchCommand::Undo => WorkbenchIcon::Undo,
        WorkbenchCommand::Redo => WorkbenchIcon::Redo,
        WorkbenchCommand::ZoomIn => WorkbenchIcon::ZoomIn,
        WorkbenchCommand::ZoomOut => WorkbenchIcon::ZoomOut,
        WorkbenchCommand::ZoomFit => WorkbenchIcon::ZoomFit,
        _ => return None,
    };
    Some(icon)
}

/// The icon a feature command's menu row shows, by the rule
/// [`command_icon`] follows.
pub(in crate::workbench) fn feature_command_icon(key: CommandKey) -> Option<WorkbenchIcon> {
    if let Some(command) = HardcopyCommand::from_key(key) {
        return match command {
            HardcopyCommand::PrintHardcopy => Some(WorkbenchIcon::File),
            _ => None,
        };
    }
    if let Some(command) = DesignCommand::from_key(key) {
        return match command {
            DesignCommand::VisibilityOptions => Some(WorkbenchIcon::Visibility),
            DesignCommand::SelectTool => Some(WorkbenchIcon::Select),
            DesignCommand::CycleGrid => Some(WorkbenchIcon::Grid),
            DesignCommand::PlaceInstance => Some(WorkbenchIcon::Instance),
            DesignCommand::PlaceWire => Some(WorkbenchIcon::Wire),
            DesignCommand::PlaceBus => Some(WorkbenchIcon::Bus),
            DesignCommand::PlaceBusTap => Some(WorkbenchIcon::BusTap),
            DesignCommand::PlaceJunction => Some(WorkbenchIcon::Junction),
            DesignCommand::PlaceNoConnect => Some(WorkbenchIcon::NoConnect),
            DesignCommand::PlaceLabel => Some(WorkbenchIcon::Label),
            DesignCommand::PlaceOffSheetConnector => Some(WorkbenchIcon::ArrowRight),
            DesignCommand::PlaceProbe => Some(WorkbenchIcon::Probe),
            DesignCommand::PlaceText => Some(WorkbenchIcon::Text),
            DesignCommand::PlaceSpiceDirective => Some(WorkbenchIcon::Netlist),
            DesignCommand::PlaceRectangle => Some(WorkbenchIcon::Rectangle),
            DesignCommand::PlaceLine => Some(WorkbenchIcon::Line),
            DesignCommand::PlacePolygon => Some(WorkbenchIcon::Polygon),
            DesignCommand::PlaceArc => Some(WorkbenchIcon::Arc),
            DesignCommand::PlacePin => Some(WorkbenchIcon::Pin),
            DesignCommand::DescendHierarchyDirect => Some(WorkbenchIcon::Layers),
            DesignCommand::AscendHierarchy => Some(WorkbenchIcon::ArrowUp),
            DesignCommand::RotateSelection => Some(WorkbenchIcon::Rotate),
            DesignCommand::MirrorSelectionHorizontal => Some(WorkbenchIcon::Mirror),
            DesignCommand::MirrorSelectionVertical => Some(WorkbenchIcon::MirrorVertical),
            DesignCommand::ExitSymbolInPlace => Some(WorkbenchIcon::ArrowUp),
            _ => None,
        };
    }
    if let Some(command) = ProjectCommand::from_key(key) {
        return match command {
            ProjectCommand::ProjectLauncher => Some(WorkbenchIcon::Folder),
            ProjectCommand::NewProject | ProjectCommand::NewCell => Some(WorkbenchIcon::Add),
            ProjectCommand::Save => Some(WorkbenchIcon::Save),
            _ => None,
        };
    }
    if let Some(command) = SimulateCommand::from_key(key) {
        return match command {
            SimulateCommand::Run => Some(WorkbenchIcon::Run),
            SimulateCommand::Stop => Some(WorkbenchIcon::Stop),
            SimulateCommand::Page(SimulationPage::Solver) => Some(WorkbenchIcon::Sliders),
            _ => None,
        };
    }
    if let Some(command) = SourceCommand::from_key(key) {
        return match command {
            SourceCommand::ManageSourceDocument => Some(WorkbenchIcon::Folder),
            SourceCommand::CompileVerilogA => Some(WorkbenchIcon::Netlist),
            SourceCommand::CancelVerilogACompile => Some(WorkbenchIcon::Stop),
            SourceCommand::VerilogABuildSettings => Some(WorkbenchIcon::Sliders),
            SourceCommand::VerilogAPlace => Some(WorkbenchIcon::Place),
            SourceCommand::FindCodeDocument => Some(WorkbenchIcon::Search),
            SourceCommand::CompareGeneratedRevisions => Some(WorkbenchIcon::Compare),
            SourceCommand::ExportNetlist => Some(WorkbenchIcon::Export),
            _ => None,
        };
    }
    if let Some(command) = ModelsCommand::from_key(key) {
        return match command {
            ModelsCommand::AddModelFile => Some(WorkbenchIcon::Add),
            ModelsCommand::ModelNew => Some(WorkbenchIcon::NewFile),
            ModelsCommand::ModelSaveRevision => Some(WorkbenchIcon::Save),
            _ => None,
        };
    }
    match ResultsCommand::from_key(key)? {
        ResultsCommand::ImportResultDataset => Some(WorkbenchIcon::Folder),
        ResultsCommand::WaveformCalculator => Some(WorkbenchIcon::Sliders),
        ResultsCommand::CompareResultDatasets => Some(WorkbenchIcon::Compare),
        ResultsCommand::ExportWaveformsCsv => Some(WorkbenchIcon::Export),
        _ => None,
    }
}
