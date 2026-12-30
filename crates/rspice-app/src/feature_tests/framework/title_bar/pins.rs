//! The pin of every menu: each menu's rows exactly, read in every context
//! that changes what a menu shows, so a change to a menu is a change to
//! these lists.

use super::*;

/// Every row `entries` show for `app`, hidden ones included, as
/// `label | command id | key | state`, then `| checked` or `| unchecked` for
/// a row that switches a state; separators read `---` and a submenu row
/// `label >`. Keys are the Windows desktop ones.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn menu_pin(entries: &[MenuEntry], app: &RSpiceApp) -> Vec<String> {
    menu_pin_on(entries, app, egui::os::OperatingSystem::Windows)
}

/// `entries` as rows read on the desktop on `os`, a submenu's rows under
/// its row, indented.
pub(super) fn menu_pin_on(
    entries: &[MenuEntry],
    app: &RSpiceApp,
    os: egui::os::OperatingSystem,
) -> Vec<String> {
    use rspice_app_state::state::command_catalog::CommandPlatform;
    let platform = if os.is_mac() {
        CommandPlatform::Mac
    } else {
        CommandPlatform::Desktop
    };
    menu_pin_for(entries, app, platform, os)
}

/// `entries` as rows read on `platform` and `os`.
pub(super) fn menu_pin_for(
    entries: &[MenuEntry],
    app: &RSpiceApp,
    platform: rspice_app_state::state::command_catalog::CommandPlatform,
    os: egui::os::OperatingSystem,
) -> Vec<String> {
    fn pin(rows: &[menu_entries::MenuRow], indent: &str, out: &mut Vec<String>) {
        for row in rows {
            match row {
                menu_entries::MenuRow::Command(row) => {
                    let state = match row.availability {
                        CommandAvailability::Available => "on".to_owned(),
                        CommandAvailability::Disabled(reason) => format!("off: {reason}"),
                        CommandAvailability::Hidden => "hidden".to_owned(),
                    };
                    let mark = match (row.checked, row.radio) {
                        (Some(true), true) => " | selected",
                        (Some(false), true) => " | unselected",
                        (Some(true), false) => " | checked",
                        (Some(false), false) => " | unchecked",
                        (None, _) => "",
                    };
                    out.push(format!(
                        "{indent}{} | {} | {} | {state}{mark}",
                        row.label,
                        row.command.as_str(),
                        row.shortcut
                    ));
                }
                menu_entries::MenuRow::Separator => out.push(format!("{indent}---")),
                menu_entries::MenuRow::Submenu { label, rows, .. } => {
                    out.push(format!("{indent}{label} >"));
                    pin(rows, &format!("{indent}  "), out);
                }
            }
        }
    }
    let mut out = Vec::new();
    pin(
        &menu_entries::resolve_menu_rows(entries, app, platform, os),
        "",
        &mut out,
    );
    out
}

/// The application with no project open: the start screen.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn no_project_app() -> RSpiceApp {
    let mut app = title_test_app();
    app.state.close_project_session();
    app
}

/// The application with the Design workspace showing a symbol view.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn symbol_view_app() -> RSpiceApp {
    use rspice_app_state::state::{
        Cell, CellViewRef, Library, Point, SymbolDocument, SymbolShape, View, ViewType,
    };
    let mut app = title_test_app();
    let mut library = Library::new("work");
    let mut cell = Cell::new("amp");
    cell.add_view(View::new("schematic", ViewType::Schematic));
    let mut view = View::new("symbol", ViewType::Symbol);
    SymbolDocument {
        body: vec![SymbolShape::Dot {
            center: Point::new(20, 0),
            radius: 2,
        }],
        ..SymbolDocument::default()
    }
    .store_in_view(&mut view)
    .expect("a symbol stores");
    cell.add_view(view);
    library.add_cell(cell);
    app.state.model.library_manager.add_library(library);
    app.state
        .open_workspace_view(CellViewRef::new("work", "amp", "symbol"));
    app.state.workbench.activate(Workspace::Design);
    app
}

/// The application with the Design workspace showing a Verilog-A view.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn veriloga_view_app() -> RSpiceApp {
    use rspice_app_state::state::{Cell, CellViewRef, Library, View, ViewType};
    let mut app = title_test_app();
    let mut library = Library::new("work");
    let mut cell = Cell::new("gain");
    let mut view = View::new("veriloga", ViewType::VerilogA);
    view.metadata
        .insert("veriloga.module".to_owned(), "gain".to_owned());
    cell.add_view(view);
    library.add_cell(cell);
    app.state.model.library_manager.add_library(library);
    app.state
        .open_workspace_view(CellViewRef::new("work", "gain", "veriloga"));
    app.state.workbench.activate(Workspace::Design);
    app
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn source_editor_app() -> RSpiceApp {
    let mut app = title_test_app();
    app.state.workbench.active_source_editor = Some(
        rspice_app_workbench::workbench::text_editor::text_editor_commands::ActiveSourceEditor {
            id: Id::new("menu-pin-source"),
            editable: true,
            can_undo: true,
            can_redo: true,
            has_selection: false,
            navigable: true,
            block_comments: false,
        },
    );
    app
}

/// Each menu's rows exactly, for an open project with nothing selected and
/// for a source editor in front, so a change to what a menu shows is a
/// change to this list.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn every_menu_shows_exactly_its_pinned_rows() {
    let mut mismatches = Vec::new();
    let mut check = |name: &str, actual: Vec<String>, expected: &[&str]| {
        if actual != expected {
            mismatches.push(format!(
                "{name}:\n{}",
                actual
                    .iter()
                    .map(|line| format!("        {line:?},"))
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
        }
    };
    for (menu, expected) in PINNED_MENUS {
        check(
            menu.label(),
            menu_pin(application_menu_entries(menu), &title_test_app()),
            expected,
        );
    }
    for (menu, expected) in PINNED_SOURCE_EDITOR_MENUS {
        check(
            &format!("{} with a source editor", menu.label()),
            menu_pin(application_menu_entries(menu), &source_editor_app()),
            expected,
        );
    }
    for (menu, expected) in PINNED_SYMBOL_MENUS {
        check(
            &format!("{} with a symbol open", menu.label()),
            menu_pin(application_menu_entries(menu), &symbol_view_app()),
            expected,
        );
    }
    for (menu, expected) in PINNED_NO_PROJECT_MENUS {
        check(
            &format!("{} with no project open", menu.label()),
            menu_pin(application_menu_entries(menu), &no_project_app()),
            expected,
        );
    }
    check(
        "Compact Menu button",
        menu_pin(title_test_app().compact_menu(), &title_test_app())
            .into_iter()
            .filter(|row| !row.starts_with(' '))
            .collect(),
        &PINNED_COMPACT_MENU,
    );
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n\n"));
}

/// Specifications is one command in one place: a single row across the menu
/// bar, with a project open or not, a single palette entry and a button on
/// the Results toolbar, and from Results it opens Verify on its
/// Specifications view.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn specifications_is_one_command_that_opens_verify_on_its_view() {
    use rspice_app_results::workbench::chrome::toolbar::results::offered_tool_groups;
    use rspice_app_workbench::workbench::app::command_palette::palette_commands;

    let names_specifications = |text: &str| text.to_lowercase().contains("specification");
    for (context, app) in [
        ("a drawing", title_test_app()),
        ("no project", no_project_app()),
    ] {
        let rows = ALL_MENUS
            .into_iter()
            .flat_map(|menu| menu_pin(application_menu_entries(menu), &app))
            .filter(|row| names_specifications(row))
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), 1, "with {context}: {rows:?}");
        assert!(
            rows[0].starts_with("Specifications | verify-specifications |"),
            "with {context}: {rows:?}"
        );
    }

    let mut app = title_test_app();
    let listed = palette_commands(&app)
        .map(|command| command.key())
        .filter(|key| {
            command_registry()
                .spec(*key)
                .is_some_and(|spec| names_specifications(spec.label))
        })
        .collect::<Vec<_>>();
    assert_eq!(listed, [ids::VERIFY_SPECIFICATIONS]);

    app.state.workbench.workspace = Workspace::Results;
    app.state.simulate.verification_page = VerificationPage::Corners;
    let offered = offered_tool_groups()
        .flatten()
        .map(|&(key, _)| key)
        .collect::<Vec<_>>();
    assert!(offered.contains(&ids::VERIFY_SPECIFICATIONS), "{offered:?}");

    app.execute_command_key(ids::VERIFY_SPECIFICATIONS);
    assert_eq!(app.state.workbench.workspace, Workspace::Verify);
    assert_eq!(
        app.state.simulate.verification_page,
        VerificationPage::Specifications
    );
}

#[cfg(not(target_arch = "wasm32"))]
const PINNED_MENUS: [(ApplicationMenu, &[&str]); 10] = [
    (
        ApplicationMenu::File,
        &[
            "New project… | new-project | Ctrl+Shift+N | on",
            "New cell… | new-cell | Ctrl+N | on",
            "New cell view… | new-view |  | on",
            "New Verilog-A device… | new-veriloga-device |  | on",
            "New deck… | new-deck |  | on",
            "---",
            "Open project… | open-project | Ctrl+O | on",
            "Open from cloud… | open-from-cloud |  | hidden",
            "Open deck… | open-netlist | Ctrl+Shift+L | on",
            "Open from Web… | open-from-web |  | hidden",
            "Open recent >",
            "  ---",
            "  All projects… | project-launcher | Ctrl+Shift+O | on",
            "---",
            "Close | close-document | Ctrl+W | off: no closable document is active",
            "Close others | close-other-documents |  | off: no other closable document is open",
            "Close all | close-all-documents |  | off: no closable document is open",
            "Close project… | close-project | Ctrl+Shift+W | on",
            "---",
            "Save | save-project | Ctrl+S | on",
            "Save as… | save-project-as | Ctrl+Alt+Shift+S | on",
            "Save a copy… | save-project-copy |  | on",
            "Save to cloud… | save-to-cloud |  | hidden",
            "Versions in the cloud… | cloud-versions |  | hidden",
            "Pack with results… | pack-project-with-results |  | off: save the project to a file first",
            "Save deck as… | save-deck-as |  | off: no deck is open",
            "New deck from netlist… | save-netlist-as-deck |  | off: the netlist has not been generated",
            "Revert to saved… | revert-document |  | off: active document has no changes to revert",
            "Project properties… | project-properties |  | on",
            "---",
            "Add model file… | add-model-file | Alt+A | on",
            "Add model folder… | add-model-folder |  | hidden",
            "Import >",
            "  Verilog-A… | import-veriloga |  | on",
            "  LTspice schematic (.asc)… | import-ltspice-schematic |  | on",
            "  LTspice symbol (.asy)… | import-ltspice-symbol |  | on",
            "  QSPICE schematic (.qsch)… | import-qspice-schematic |  | on",
            "  KiCad schematic (.kicad_sch)… | import-kicad-schematic |  | on",
            "  Result dataset… | import-dataset |  | on",
            "  Schematic into new cell view… | open-schematic |  | on",
            "Export >",
            "  Image or PDF… | export-active-view | Ctrl+Alt+Shift+E | off: the view has nothing to export",
            "  SPICE netlist… | export-netlist-spice |  | off: No circuit to export. Add components first.",
            "  Result dataset… | export-results |  | off: no result dataset is available",
            "  Deck… | export-deck |  | off: no deck is open",
            "  Deck and files (ZIP)… | export-deck-files |  | off: no deck is open",
            "---",
            "Publish… | publish |  | hidden",
            "Published pages… | published-pages |  | hidden",
            "Live session… | live-session |  | hidden",
            "---",
            "Print… | print-hardcopy | Ctrl+P | off: the view has nothing to print",
            "---",
            "Exit | exit-rspice | Alt+F4 | on",
        ],
    ),
    (
        ApplicationMenu::Edit,
        &[
            "Undo | undo | Ctrl+Z | off: nothing to undo",
            "Redo | redo | Ctrl+Shift+Z | off: nothing to redo",
            "Repeat last command | repeat-last-command | . | off: no placement or edit has run yet",
            "---",
            "Cut | cut-selection | Ctrl+X | off: select an editable object",
            "Copy | copy-selection | Ctrl+C | off: select an editable object",
            "Copy as image | copy-as-image |  | off: the view has nothing to draw",
            "Paste | paste-selection | Ctrl+V | on",
            "Duplicate | duplicate-selection | Ctrl+D | off: select an editable object",
            "Delete | delete-selection | Delete | off: select an editable object",
            "---",
            "Select all | select-all | Ctrl+A | on",
            "Deselect all | deselect-all |  | off: nothing is selected",
            "Select >",
            "  Instances | select-instances |  | off: the sheet has no instances",
            "  Wires | select-wires |  | off: the sheet has no wires",
            "  Net labels | select-net-labels |  | off: the sheet has no net labels",
            "  Pins | select-pins |  | off: the sheet has no pins",
            "  Text | select-text |  | off: the sheet has no text",
            "  Shapes | select-shapes |  | off: the sheet has no shapes",
            "Selection filter >",
            "  Parts and pins | selection-filter-parts |  | on | checked",
            "  Wires and buses | selection-filter-wires |  | on | checked",
            "  Net labels | selection-filter-labels |  | on | checked",
            "  Notes, shapes and probes | selection-filter-annotations |  | on | checked",
            "---",
            "Move | move-selection | M | off: select an editable object",
            "Stretch | stretch-selection | S | off: select an editable object",
            "Create array… | array-selection |  | off: select an editable object",
            "Replace instance… | replace-instance |  | off: select an editable object",
            "Swap to RSpice symbols | swap-to-rspice-symbols |  | off: no part here draws an imported symbol",
            "Bulk edit… | design-bulk-tools |  | on",
            "---",
            "Rename… | rename-selection | F2 | off: select one editable component, net label, or declared bus",
            "Properties… | object-properties | Q | off: select one inspectable object",
            "---",
            "Find… | find-design | Ctrl+F | on",
            "Find and replace… | find-replace | Ctrl+H | on",
            "Find next | find-next | F3 | off: type what to find in the Navigator's search box",
            "Find previous | find-previous | Shift+F3 | off: type what to find in the Navigator's search box",
            "---",
            "Preferences… | preferences | Ctrl+, | on",
        ],
    ),
    (
        ApplicationMenu::View,
        &[
            "Zoom in | zoom-in | + | on",
            "Zoom out | zoom-out | − | on",
            "Zoom 100% | zoom-one-to-one | Ctrl+0 | on",
            "Fit drawing sheet | canvas-fit-sheet | F | on",
            "Fit content | canvas-fit-content | Shift+F | on",
            "Zoom to selection | zoom-to-selection |  | off: nothing is selected",
            "Zoom box | zoom-box | Z | on",
            "Zoom previous | zoom-previous | Shift+W | off: the view has not changed yet",
            "Zoom next | zoom-next | Shift+Z | hidden",
            "---",
            "Grid >",
            "  Dots | grid-dots |  | on | selected",
            "  Lines | grid-lines |  | on | unselected",
            "  Off | grid-off |  | on | unselected",
            "  ---",
            "  Grid, snap and routing… | grid-snap-routing |  | on",
            "Display options… | visibility-options |  | on",
            "---",
            "Navigator | toggle-navigator | Ctrl+B | on | checked",
            "Inspector | toggle-inspector | Ctrl+I | on | checked",
            "Console | console | Ctrl+J | on | unchecked",
            "Show plot | show-plot | Ctrl+\\ | off: no retained result dataset is available | unchecked",
            "Problems | open-problems |  | on",
            "---",
            "Project >",
            "  Overview | project-overview |  | on",
            "  Library Manager | project-library |  | on",
            "  Configuration | project-testbench-configuration |  | on",
            "  Dependencies | project-dependencies |  | on",
            "---",
            "Full screen | full-screen | F11 | on | unchecked",
        ],
    ),
    (
        ApplicationMenu::Design,
        &[
            "Descend | descend-selected-instance | Shift+E | off: select one hierarchical, Verilog-A or subcircuit instance",
            "Descend with options… | descend-hierarchy | H | off: select one hierarchical, Verilog-A or subcircuit instance",
            "Return to parent | ascend-hierarchy | Shift+H | off: already at top hierarchy",
            "Edit symbol in place | edit-symbol-in-place | Shift+X | off: select one instance",
            "Create hierarchy… | create-hierarchy |  | off: select one or more instances, with no port, probe, bus, tap or piece of a wire",
            "Create symbol from schematic | create-symbol-from-schematic |  | on",
            "Symbol for subcircuit… | symbol-for-subcircuit |  | off: this project holds no subcircuit",
            "Update all instances | update-all-instances |  | off: every instance matches its master's current interface",
            "---",
            "Place >",
            "  Instance… | place-instance | Shift+I | on",
            "  Wire | place-wire | W | on",
            "  Bus | place-bus | B | on",
            "  Bus tap | place-bus-tap | T | on",
            "  Net label | place-label | N | on",
            "  Off-sheet connector | place-off-sheet-connector |  | on",
            "  Pins… | place-pin | Shift+P | on",
            "  Junction | place-junction | J | on",
            "  No-connect | place-no-connect | X | on",
            "  Text or note… | place-text | Shift+T | on",
            "  SPICE directive… | place-spice-directive | Shift+S | on",
            "  Shape >",
            "    Rectangle | place-rectangle |  | on",
            "    Line | place-line |  | on",
            "    Polygon | place-polygon |  | on",
            "    Arc | place-arc |  | on",
            "  ---",
            "  Resistor | place-resistor | R | on",
            "  Capacitor | place-capacitor | C | on",
            "  Inductor | place-inductor | L | on",
            "  Diode | place-diode | D | on",
            "  Voltage source | place-voltage-source | V | on",
            "  Current source | place-current-source | I | on",
            "  Ground | place-ground | Shift+G | on",
            "Arrange >",
            "  Rotate clockwise | rotate-selection | Ctrl+R | off: select an editable object",
            "  Rotate counter-clockwise | rotate-selection-ccw | Ctrl+Shift+R | off: select an editable object",
            "  Mirror about vertical axis | mirror-selection-horizontal | Ctrl+M | off: select an editable object",
            "  Mirror about horizontal axis | mirror-selection-vertical | Ctrl+Shift+M | off: select an editable object",
            "  ---",
            "  Align left | align-selection-left |  | off: Select at least two compatible objects to align",
            "  Align horizontal centers | align-selection-horizontal-centers |  | off: Select at least two compatible objects to align",
            "  Align right | align-selection-right |  | off: Select at least two compatible objects to align",
            "  Align top | align-selection-top |  | off: Select at least two compatible objects to align",
            "  Align vertical centers | align-selection-vertical-centers |  | off: Select at least two compatible objects to align",
            "  Align bottom | align-selection-bottom |  | off: Select at least two compatible objects to align",
            "  ---",
            "  Distribute horizontally | distribute-selection-horizontal |  | off: Select at least three compatible objects to distribute",
            "  Distribute vertically | distribute-selection-vertical |  | off: Select at least three compatible objects to distribute",
            "  ---",
            "  Snap selection to grid | snap-selection-to-grid |  | off: select an editable object",
            "  Join collinear wires | join-collinear-wires |  | on",
            "  Align matching pins | align-matching-pins |  | off: Select two blocks without wires or annotations",
            "  Arrange net labels | arrange-net-labels |  | on",
            "  Reset label position | reset-label-position |  | off: select a moved part label or a locked net name",
            "Standard values >",
            "  Snap to standard value | snap-to-standard-value |  | off: select a resistor, capacitor or inductor whose value is off the series",
            "  ---",
            "  E6 | standard-values-e6 |  | on | unselected",
            "  E12 | standard-values-e12 |  | on | unselected",
            "  E24 | standard-values-e24 |  | on | selected",
            "  E48 | standard-values-e48 |  | on | unselected",
            "  E96 | standard-values-e96 |  | on | unselected",
            "  E192 | standard-values-e192 |  | on | unselected",
            "Sheet >",
            "  Previous sheet | previous-sheet | PageUp | off: the active cell view has a single sheet",
            "  Next sheet | next-sheet | PageDown | off: the active cell view has a single sheet",
            "  New sheet | new-sheet | Ctrl+Alt+N | on",
            "  Duplicate sheet | duplicate-sheet |  | on",
            "  Delete… | delete-sheet |  | off: the active cell view has a single sheet",
            "  ---",
            "  Sheet properties | page-setup | Ctrl+Alt+Shift+P | on",
            "  Sheet defaults… | sheet-defaults |  | on",
            "---",
            "Cell parameters… | cell-parameters |  | off: open the schematic or the symbol of a cell drawn as a schematic",
            "Renumber parts… | renumber-parts |  | on",
            "Clean up schematic… | clean-up-schematic |  | on",
            "Highlight net | highlight-net | ` | off: select a wire, a net label or a pin",
            "---",
            "Check cellview | check-cellview | Ctrl+E | on",
            "Check design | check-design |  | on",
            "Violations >",
            "  Next violation | next-violation | ] | off: no check has run",
            "  Previous violation | previous-violation | [ | off: no check has run",
            "  ---",
            "  Clear check results | clear-checks |  | off: no check has run",
            "Design rule setup… | design-rule-setup |  | on",
        ],
    ),
    (
        ApplicationMenu::Simulate,
        &[
            "New test | new-test |  | on",
            "Compare with… | compare-tests |  | off: the project has no other test to compare it with",
            "Export setup… | export-test-setup |  | on",
            "Import setup… | import-test-setup |  | on",
            "---",
            "Add analysis… | add-analysis |  | on",
            "---",
            "Setup >",
            "  Analyses | simulation-analyses |  | on",
            "  Stimuli | simulation-excitations |  | on",
            "  Variables | simulation-variables |  | on",
            "  Outputs | simulation-outputs |  | on",
            "  Corners & sweeps | simulation-run-set |  | on",
            "  Monte Carlo | simulation-monte-carlo |  | on",
            "  Optimization | simulation-optimization |  | on",
            "  Models | simulation-models |  | on",
            "  Connect rules | simulation-connect-rules |  | on",
            "  Options | simulation-solver |  | on",
            "  ---",
            "  Configuration sets… | configuration-sets |  | on",
            "Stimulus Library >",
            "  Open Stimulus Library | stimulus | Alt+4 | on",
            "  ---",
            "  New stimulus | stimulus-new |  | on",
            "  Duplicate stimulus | stimulus-duplicate |  | off: select a stimulus in the Stimulus Library",
            "  Delete stimulus | stimulus-delete |  | off: select a stimulus in the Stimulus Library",
            "  Place a source that follows the stimulus | stimulus-place |  | off: select a stimulus in the Stimulus Library",
            "  ---",
            "  Use stimulus… | stimulus-use |  | off: select an independent source",
            "  Open in Stimulus Library | stimulus-open-in-library |  | off: select an independent source",
            "  Make local copy | stimulus-make-local-copy |  | off: select an independent source",
            "  Save as stimulus… | stimulus-save-from-source |  | off: select an independent source",
            "  ---",
            "  Import stimuli… | stimulus-import |  | on",
            "  Export stimuli… | stimulus-export |  | off: select a stimulus in the Stimulus Library",
            "  Copy stimuli from another project… | stimulus-copy-from-project |  | on",
            "---",
            "Check | check | Ctrl+F5 | on",
            "Run | start-run | F5 | on",
            "Run enabled tests | run-enabled-tests | Ctrl+Shift+F5 | on",
            "Stop | stop-run | Shift+F5 | off: no simulation is running",
            "Open generated netlist | generated-netlist | Ctrl+L | on",
            "---",
            "Probe | place-probe | P | on",
            "Annotate DC operating point | annotate-operating-point |  | on | checked",
            "Annotate transient voltages | annotate-transient-voltages |  | on | unchecked",
            "Operating-point table | result-operating-point |  | off: Requires the active analysis to be a DC operating-point result carrying a node DC solution, a device operating-point report, or a retained operating-point payload",
        ],
    ),
    (
        ApplicationMenu::Results,
        &[
            "Data browser | dataset-browser |  | off: no retained result dataset is available",
            "Waveforms | waveforms |  | on",
            "View as >",
            "  DC sweep | result-dc-sweep |  | hidden",
            "  Bode | result-bode |  | hidden",
            "  Nyquist | result-nyquist |  | hidden",
            "  S-parameters | result-s-parameters |  | hidden",
            "  Smith chart | result-smith |  | hidden",
            "  Polar response | result-polar |  | hidden",
            "  Pole-zero | result-pole-zero |  | hidden",
            "  Floquet | result-floquet |  | hidden",
            "  Transfer function | result-transfer-function |  | hidden",
            "  Network matrix | result-network-matrix |  | hidden",
            "  FFT | result-fft |  | hidden",
            "  Harmonic balance tones | result-harmonic-balance |  | hidden",
            "  Phase noise | result-phase-noise |  | hidden",
            "  Noise contribution | result-noise |  | hidden",
            "  Sensitivity contribution | result-sensitivity-contribution |  | hidden",
            "  Eye diagram | result-eye |  | hidden",
            "  Histogram | result-histogram |  | hidden",
            "  Correlation scatter | result-scatter |  | hidden",
            "  Box and violin | result-distribution |  | hidden",
            "  Event history | result-events |  | hidden",
            "  Optimization | result-optimization |  | hidden",
            "  Sweep | result-sweep |  | hidden",
            "  Sample table | result-table |  | hidden",
            "---",
            "New result document… | create-result-document |  | off: no retained result dataset is available",
            "Open result document… | open-result-document |  | off: open a result in Results",
            "Save view as document | save-view-as-document | Shift+N | off: open a result in Results",
            "Document >",
            "  Rename document… | rename-result-document |  | off: open a result in Results",
            "  Duplicate document | duplicate-result-document |  | off: open a result in Results",
            "  Delete document | delete-result-document |  | off: open a result in Results",
            "Add pane… | visualization-add-pane |  | off: open an active result document",
            "Compare datasets… | compare-datasets | Shift+B | off: open an active result document",
            "Add measurement… | measurement-library | Shift+E | off: open a result in Results",
            "Family slicing and pivot… | family-slicing |  | off: open a result in Results",
            "---",
            "Cursors >",
            "  A and B cursors | toggle-cursor-tool | C | off: open a result in Results | checked",
            "  Step the other cursor | switch-stepping-cursor | Shift+S | off: place a cursor in Results",
            "  Link A/B cursors | toggle-linked-cursors | Shift+C | off: open a result in Results | unchecked",
            "  ---",
            "  Cursor to next sample | cursor-to-next-sample | Right | off: open a result in Results",
            "  Cursor to previous sample | cursor-to-previous-sample | Left | off: open a result in Results",
            "  Cursor to next peak | cursor-to-next-peak | Shift+Right | off: open a result in Results",
            "  Cursor to previous peak | cursor-to-previous-peak | Shift+Left | off: open a result in Results",
            "  Cursor to next crossing | cursor-to-next-crossing | Alt+Right | off: open a result in Results",
            "  Cursor to previous crossing | cursor-to-previous-crossing | Alt+Left | off: open a result in Results",
            "  Cursor to maximum | cursor-to-maximum | Shift+Up | off: open a result in Results",
            "  Cursor to minimum | cursor-to-minimum | Shift+Down | off: open a result in Results",
            "  Cursor to next difference | cursor-to-next-difference |  | off: open a result in Results",
            "  Cursor to previous difference | cursor-to-previous-difference |  | off: open a result in Results",
            "  ---",
            "  Place cursor A | cursor-a-at-pointer | A | off: open a result in Results",
            "  Place cursor B | cursor-b-at-pointer | B | off: open a result in Results",
            "  Add horizontal cursor | horizontal-cursor-at-pointer | H | off: open a result in Results",
            "Markers and notes >",
            "  Add vertical marker | vertical-marker-at-pointer | V | off: open a result in Results",
            "  Add point marker | point-marker-at-pointer | M | off: open a result in Results",
            "  Add delta marker | delta-marker-at-pointer | D | off: open a result in Results",
            "  Place marker at cursor A | marker-at-cursor | Shift+M | off: place cursor A on a waveform in Results",
            "  ---",
            "  Marker properties… | marker-properties | Shift+Q | off: open a result in Results",
            "  ---",
            "  Add note | note-at-pointer | L | off: open a result in Results",
            "Overlay previous runs >",
            "  None | overlay-previous-runs-off |  | off: open a result in Results | selected",
            "  The previous run | overlay-previous-run |  | off: open a result in Results | unselected",
            "  The previous 2 runs | overlay-previous-2-runs |  | off: open a result in Results | unselected",
            "  The previous 3 runs | overlay-previous-3-runs |  | off: open a result in Results | unselected",
            "Fit Y to visible X | fit-y-to-visible-x |  | off: open a waveform sheet in Results",
            "Zoom X only | zoom-x-only | X | off: open a result in Results",
            "Zoom Y only | zoom-y-only | Y | off: open a result in Results",
            "Plot against… | plot-against |  | off: click a waveform strip in Results",
            "Minor grid | toggle-minor-grid | Shift+G | off: open a result in Results | unchecked",
            "Plot properties… | plot-properties |  | off: open a result in Results",
            "Calculator | calculator | E | on",
            "Selected trace >",
            "  Send to calculator | send-trace-to-calculator |  | off: select a trace in Results",
            "  Spectrum | trace-spectrum |  | off: select a trace in Results",
            "  Save as stimulus | trace-save-as-stimulus |  | off: select a trace in Results",
            "---",
            "History >",
            "  Newer run | newer-run | PageUp | off: open a result in Results",
            "  Older run | older-run | PageDown | off: open a result in Results",
            "  ---",
            "  Open run in Results | open-run-in-results |  | off: the selected run has no retained dataset to open in Results",
            "  Open producing test | open-producing-plan |  | off: no run is selected",
            "  Open run input | open-task-deck |  | off: no run is selected",
            "  Open producing run log | reveal-producer-log |  | off: no run is selected",
            "  ---",
            "  Restore deleted runs | restore-deleted-runs |  | off: no run has been deleted since the project opened",
            "  Clear result history… | clear-results |  | off: no result dataset is available",
        ],
    ),
    (
        ApplicationMenu::Verify,
        &[
            "Specifications | verify-specifications |  | on",
            "Corners | verify-corners |  | on",
            "Monte Carlo | verify-monte-carlo |  | on",
            "Checks | verify-checks |  | on",
            "Reference | verify-reference |  | on",
        ],
    ),
    (
        ApplicationMenu::Tools,
        &[
            "Models | models | Alt+7 | on",
            "Find part… | find-part | Ctrl+F | on",
            "Place part | place-model-part | Alt+P | off: no part is chosen in the Models workspace",
            "Replace model… | replace-model |  | off: no part is chosen in the Models workspace",
            "Update part to newer model… | update-part |  | off: no part is chosen in the Models workspace",
            "New model… | model-new |  | on",
            "Edit model… | model-editor | Ctrl+E | off: no part is chosen in the Models workspace",
            "Edit a copy in this project | model-create-project-copy |  | off: no part is chosen in the Models workspace",
            "Save model | model-save-revision |  | off: no model is being edited",
            "Model file >",
            "  Locate… | locate-model-file |  | off: no model file is chosen in the Models workspace",
            "  Reload | reload-model-file |  | off: no model file is chosen in the Models workspace",
            "  Copy into project | copy-model-file-into-project |  | off: no model file is chosen in the Models workspace",
            "  Remove… | remove-model-file |  | off: no model file is chosen in the Models workspace",
            "---",
            "Netlist | netlist | Alt+8 | on",
        ],
    ),
    (
        ApplicationMenu::Window,
        &[
            "New window… | new-application-window | Ctrl+Alt+Shift+N | on",
            "Move document to >",
            "  New window… | detach-document |  | on",
            "  Another window… | move-document-window |  | off: create another application window before moving this document",
            "Reattach document | reattach-document |  | off: the active document is already in the main window",
            "Merge all windows… | consolidate-windows |  | off: there are no detached application windows",
            "Recover off-screen windows… | monitor-recovery |  | off: there are no secondary application windows to recover",
            "Pop out plot | pop-out-plot |  | off: no retained result dataset is available",
            "Dock plot | dock-plot |  | off: the plot is in the dock",
            "---",
            "Workspace >",
            "  Project | project | Alt+1 | on",
            "  Design | design | Alt+2 | on",
            "  Simulate | simulate | Alt+3 | on",
            "  Stimulus Library | stimulus | Alt+4 | on",
            "  Results | results | Alt+5 | on",
            "  Verify | verify | Alt+6 | on",
            "  Models | models | Alt+7 | on",
            "  Netlist | netlist | Alt+8 | on",
            "Previous document | previous-document | Ctrl+Shift+Tab | off: only one document is open",
            "Next document | next-document | Ctrl+Tab | off: only one document is open",
            "Previous pane | previous-pane | Shift+F6 | on",
            "Next pane | next-pane | F6 | on",
            "---",
            "Layout >",
            "  Saved layouts… | workspace-layouts |  | on",
            "  Reset layout | reset-workspace-layout |  | on",
        ],
    ),
    (
        ApplicationMenu::Help,
        &[
            "RSpice Help | help-center | F1 | on",
            "Keyboard shortcuts | command-reference |  | on",
            "Examples… | examples |  | on",
            "Release notes | release-notes |  | on",
            "---",
            "Report a problem… | system-diagnostics |  | on",
            "Check for updates… | check-for-updates |  | on",
            "---",
            "Legal and privacy | legal-privacy-center |  | on",
            "About RSpice | about |  | on",
        ],
    ),
];

#[cfg(not(target_arch = "wasm32"))]
const PINNED_SOURCE_EDITOR_MENUS: [(ApplicationMenu, &[&str]); 2] = [
    (
        ApplicationMenu::Edit,
        &[
            "Undo | undo | Ctrl+Z | on",
            "Redo | redo | Ctrl+Shift+Z | on",
            "---",
            "Cut | cut-selection | Ctrl+X | off: nothing is selected",
            "Copy | copy-selection | Ctrl+C | off: nothing is selected",
            "Paste | paste-selection | Ctrl+V | on",
            "Delete | delete-selection | Delete | on",
            "Select all | select-all | Ctrl+A | on",
            "---",
            "Find in document… | find-code | Ctrl+F | on",
            "Replace in document… | replace-code | Ctrl+H | on",
            "Find next match | find-next-code | F3 | on",
            "Find previous match | find-previous-code | Shift+F3 | on",
            "Go to line… | go-to-line | Ctrl+G | on",
            "Go to matching bracket | go-to-matching-bracket | Ctrl+Shift+\\ | on",
            "---",
            "Line >",
            "  Toggle line comment | toggle-line-comment | Ctrl+/ | on",
            "  Indent lines | indent-lines |  | on",
            "  Outdent lines | outdent-lines |  | on",
            "  Duplicate line | duplicate-line | Ctrl+D | on",
            "  Delete line | delete-line | Ctrl+Shift+K | on",
            "  Move line up | move-line-up | Alt+Up | on",
            "  Move line down | move-line-down | Alt+Down | on",
            "---",
            "Show value | show-value-at-caret | Ctrl+Shift+H | hidden",
            "Go to definition | go-to-definition | F12 | on",
            "Find references | find-references | Shift+F12 | on",
            "Rename symbol… | rename-symbol | F2 | on",
            "Format document | format-document | Ctrl+Shift+I | on",
            "---",
            "Next problem | next-problem | F8 | on",
            "Previous problem | previous-problem | Shift+F8 | on",
            "Show problem at caret | show-problem-at-caret |  | on",
            "---",
            "Preferences… | preferences | Ctrl+, | on",
        ],
    ),
    (
        ApplicationMenu::View,
        &[
            "Zoom in | zoom-in | Ctrl+= | on",
            "Zoom out | zoom-out | Ctrl+− | on",
            "Zoom 100% | zoom-one-to-one | Ctrl+0 | off: command is unavailable in this context",
            "Fit drawing sheet | canvas-fit-sheet | F | on",
            "Fit content | canvas-fit-content | Shift+F | on",
            "Zoom to selection | zoom-to-selection |  | off: nothing is selected",
            "Zoom box | zoom-box | Z | on",
            "Zoom previous | zoom-previous | Shift+W | off: the view has not changed yet",
            "Zoom next | zoom-next | Shift+Z | hidden",
            "---",
            "Grid >",
            "  Dots | grid-dots |  | on | selected",
            "  Lines | grid-lines |  | on | unselected",
            "  Off | grid-off |  | on | unselected",
            "  ---",
            "  Grid, snap and routing… | grid-snap-routing |  | on",
            "Display options… | visibility-options |  | on",
            "---",
            "Navigator | toggle-navigator | Ctrl+B | on | checked",
            "Inspector | toggle-inspector | Ctrl+I | on | checked",
            "Console | console | Ctrl+J | on | unchecked",
            "Show plot | show-plot | Ctrl+\\ | off: no retained result dataset is available | unchecked",
            "Problems | open-problems |  | on",
            "---",
            "Project >",
            "  Overview | project-overview |  | on",
            "  Library Manager | project-library |  | on",
            "  Configuration | project-testbench-configuration |  | on",
            "  Dependencies | project-dependencies |  | on",
            "---",
            "Folding >",
            "  Fold selection | fold-selection | Ctrl+Shift+[ | on",
            "  Unfold at caret | unfold-at-caret | Ctrl+Shift+] | on",
            "  Fold all | fold-all | Ctrl+Alt+[ | on",
            "  Unfold all | unfold-all | Ctrl+Alt+] | on",
            "Word wrap | toggle-word-wrap | Alt+Z | on | unchecked",
            "Full screen | full-screen | F11 | on | unchecked",
        ],
    ),
];

#[cfg(not(target_arch = "wasm32"))]
const PINNED_NO_PROJECT_MENUS: [(ApplicationMenu, &[&str]); 1] = [(
    ApplicationMenu::File,
    &[
        "New project… | new-project | Ctrl+Shift+N | on",
        "New cell… | new-cell | Ctrl+N | off: no project is open",
        "New cell view… | new-view |  | off: no project is open",
        "New Verilog-A device… | new-veriloga-device |  | off: no project is open",
        "New deck… | new-deck |  | on",
        "---",
        "Open schematic… | open-schematic |  | on",
        "Open project… | open-project | Ctrl+O | on",
        "Open from cloud… | open-from-cloud |  | hidden",
        "Open deck… | open-netlist | Ctrl+Shift+L | on",
        "Open from Web… | open-from-web |  | hidden",
        "Open recent >",
        "  ---",
        "  All projects… | project-launcher | Ctrl+Shift+O | on",
        "---",
        "Close | close-document | Ctrl+W | off: no project is open",
        "Close others | close-other-documents |  | off: no project is open",
        "Close all | close-all-documents |  | off: no project is open",
        "Close project… | close-project | Ctrl+Shift+W | off: no project is open",
        "---",
        "Save | save-project | Ctrl+S | off: no project is open",
        "Save as… | save-project-as | Ctrl+Alt+Shift+S | off: no project is open",
        "Save a copy… | save-project-copy |  | off: no project is open",
        "Save to cloud… | save-to-cloud |  | hidden",
        "Versions in the cloud… | cloud-versions |  | hidden",
        "Pack with results… | pack-project-with-results |  | off: no project is open",
        "Save deck as… | save-deck-as |  | off: no project is open",
        "New deck from netlist… | save-netlist-as-deck |  | off: no project is open",
        "Revert to saved… | revert-document |  | off: no project is open",
        "Project properties… | project-properties |  | off: no project is open",
        "---",
        "Add model file… | add-model-file | Alt+A | off: no project is open",
        "Add model folder… | add-model-folder |  | hidden",
        "Import >",
        "  Verilog-A… | import-veriloga |  | off: no project is open",
        "  LTspice schematic (.asc)… | import-ltspice-schematic |  | on",
        "  QSPICE schematic (.qsch)… | import-qspice-schematic |  | on",
        "  KiCad schematic (.kicad_sch)… | import-kicad-schematic |  | on",
        "  Result dataset… | import-dataset |  | off: no project is open",
        "Export >",
        "  Image or PDF… | export-active-view | Ctrl+Alt+Shift+E | off: no project is open",
        "  SPICE netlist… | export-netlist-spice |  | off: no project is open",
        "  Result dataset… | export-results |  | off: no project is open",
        "  Deck… | export-deck |  | off: no project is open",
        "  Deck and files (ZIP)… | export-deck-files |  | off: no project is open",
        "---",
        "Publish… | publish |  | hidden",
        "Published pages… | published-pages |  | hidden",
        "Live session… | live-session |  | hidden",
        "---",
        "Print… | print-hardcopy | Ctrl+P | off: no project is open",
        "---",
        "Exit | exit-rspice | Alt+F4 | on",
    ],
)];

#[cfg(not(target_arch = "wasm32"))]
const PINNED_SYMBOL_MENUS: [(ApplicationMenu, &[&str]); 1] = [(
    ApplicationMenu::Design,
    &[
        "Return to parent schematic | exit-symbol-in-place | Enter | hidden",
        "---",
        "Place >",
        "  Pin | symbol-pin-tool | P | on",
        "  Line | symbol-line-tool | L | on",
        "  Rectangle | symbol-rectangle-tool | R | on",
        "  Circle | symbol-circle-tool | C | on",
        "  Arc | symbol-arc-tool | A | on",
        "  Polygon | symbol-polygon-tool | Shift+L | on",
        "  Text | symbol-text-tool | T | on",
        "  ---",
        "  Update pins from schematic | update-pins-from-contract |  | off: the schematic declares no pins",
        "  Create schematic pins from symbol | create-schematic-pins-from-symbol |  | off: the schematic declares every pin of the symbol",
        "Arrange >",
        "  Rotate clockwise | rotate-selection | Ctrl+R | off: select an editable object",
        "  Rotate counter-clockwise | rotate-selection-ccw | Ctrl+Shift+R | off: select an editable object",
        "  Mirror about vertical axis | mirror-selection-horizontal | Ctrl+M | off: select an editable object",
        "  Mirror about horizontal axis | mirror-selection-vertical | Ctrl+Shift+M | off: select an editable object",
        "  ---",
        "  Align left | align-selection-left |  | off: select at least two objects",
        "  Align horizontal centers | align-selection-horizontal-centers |  | off: select at least two objects",
        "  Align right | align-selection-right |  | off: select at least two objects",
        "  Align top | align-selection-top |  | off: select at least two objects",
        "  Align vertical centers | align-selection-vertical-centers |  | off: select at least two objects",
        "  Align bottom | align-selection-bottom |  | off: select at least two objects",
        "  ---",
        "  Distribute horizontally | distribute-selection-horizontal |  | off: select at least three objects",
        "  Distribute vertically | distribute-selection-vertical |  | off: select at least three objects",
        "  ---",
        "  Snap selection to grid | snap-selection-to-grid |  | off: select an editable object",
        "---",
        "Cell parameters… | cell-parameters |  | on",
        "---",
        "Check cellview | check-cellview | Ctrl+E | on",
        "Check design | check-design |  | on",
        "Violations >",
        "  Next violation | next-violation | ] | off: the last check found no violations",
        "  Previous violation | previous-violation | [ | off: the last check found no violations",
        "  ---",
        "  Clear check results | clear-checks |  | off: no check has run",
        "Design rule setup… | design-rule-setup |  | on",
    ],
)];

#[cfg(not(target_arch = "wasm32"))]
const PINNED_COMPACT_MENU: [&str; 10] = [
    "File >",
    "Edit >",
    "View >",
    "Design >",
    "Simulate >",
    "Results >",
    "Verify >",
    "Tools >",
    "Window >",
    "Help >",
];
