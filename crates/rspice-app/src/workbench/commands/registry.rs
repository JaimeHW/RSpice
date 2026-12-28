//! Stable command metadata and the keyboard contract shared by every shell.
//!
//! A command ID is a product-facing identifier: menus, search, accessibility,
//! shortcuts, telemetry, and portable preferences all refer to the same
//! [`ShellCommand`]. Bindings are typed and platform-scoped so a browser-reserved
//! chord can never silently shadow its desktop command.

use egui::Key;

use super::vocabulary::ShellCommand;
use crate::workbench::RSpiceApp;
use rspice_app_state::state::command_catalog::{
    CommandPlatform, ShortcutBinding, ShortcutChord, ShortcutContext, ShortcutKind,
};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::CommandAvailability;
use rspice_app_workbench::workbench::framework::feature::held_back;

const ALL: &[CommandPlatform] = &CommandPlatform::ALL;
const DESKTOP: &[CommandPlatform] = CommandPlatform::DESKTOPS;
const HOST: &[CommandPlatform] = CommandPlatform::HOSTED;
const WINDOWS_AND_LINUX: &[CommandPlatform] = CommandPlatform::WINDOWS_AND_LINUX;
const MAC: &[CommandPlatform] = CommandPlatform::MAC;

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
const CLOSE_DOCUMENT: &[ShortcutBinding] = &[
    primary(chord(Key::W, true, false, false, "Ctrl+W"), DESKTOP),
    alternate(
        chord(Key::Backspace, true, false, true, "Ctrl+Shift+Backspace"),
        HOST,
    ),
];
const EXIT: &[ShortcutBinding] = &[
    primary(
        chord(Key::F4, false, true, false, "Alt+F4"),
        WINDOWS_AND_LINUX,
    ),
    primary(chord(Key::Q, true, false, false, "\u{2318}Q"), MAC),
];
// macOS leaves these two to the application, which has them in its menus.
const MINIMIZE_WINDOW: &[ShortcutBinding] =
    &[primary(chord(Key::M, true, false, false, "\u{2318}M"), MAC)];
const COMMAND_PALETTE: &[ShortcutBinding] =
    &[primary(chord(Key::K, true, false, false, "Ctrl+K"), ALL)];
// Virtuoso and ADS both repeat the last command on a bare key; `.` was
// bound nowhere.
const REPEAT_LAST_COMMAND: &[ShortcutBinding] =
    &[primary(chord(Key::Period, false, false, false, "."), ALL)];
// The mockup gives the results managers M, A and Q. Every one of those bare
// letters already has a single canonical owner in this product — move,
// symbol arc, object properties — and that one-owner rule is pinned by test
// so a reader never has to know which context they are in to predict a key.
// These commands therefore ship with no default chord; the shortcut editor
// can assign one, and the Results menu is the discoverable way in.
const FULL_SCREEN: &[ShortcutBinding] = &[
    primary(
        chord(Key::F11, false, false, false, "F11"),
        WINDOWS_AND_LINUX,
    ),
    primary(
        chord(Key::F, true, false, false, "\u{2303}\u{2318}F").with_control(),
        MAC,
    ),
    alternate(chord(Key::F, true, true, false, "Ctrl+Alt+F"), HOST),
];
const TOGGLE_NAVIGATOR: &[ShortcutBinding] =
    &[primary(chord(Key::B, true, false, false, "Ctrl+B"), ALL)];
const TOGGLE_INSPECTOR: &[ShortcutBinding] =
    &[primary(chord(Key::I, true, false, false, "Ctrl+I"), ALL)];
const TOGGLE_CONSOLE: &[ShortcutBinding] = &[
    primary(chord(Key::J, true, false, false, "Ctrl+J"), DESKTOP),
    alternate(chord(Key::J, true, true, false, "Ctrl+Alt+J"), HOST),
];
const PREVIOUS_DOCUMENT: &[ShortcutBinding] = &[
    primary(
        chord(Key::Tab, true, false, true, "Ctrl+Shift+Tab"),
        WINDOWS_AND_LINUX,
    ),
    // Command+Tab changes the application, so a Mac's tabs are on Control.
    primary(
        chord(Key::Tab, false, false, true, "\u{2303}\u{21E7}\u{21E5}").with_control(),
        MAC,
    ),
    alternate(
        chord(Key::PageUp, true, true, false, "Ctrl+Alt+Page Up"),
        HOST,
    ),
];
const NEXT_DOCUMENT: &[ShortcutBinding] = &[
    primary(
        chord(Key::Tab, true, false, false, "Ctrl+Tab"),
        WINDOWS_AND_LINUX,
    ),
    primary(
        chord(Key::Tab, false, false, false, "\u{2303}\u{21E5}").with_control(),
        MAC,
    ),
    alternate(
        chord(Key::PageDown, true, true, false, "Ctrl+Alt+Page Down"),
        HOST,
    ),
];
const NEXT_PANE: &[ShortcutBinding] = &[primary(chord(Key::F6, false, false, false, "F6"), ALL)];
const PREVIOUS_PANE: &[ShortcutBinding] =
    &[primary(chord(Key::F6, false, false, true, "Shift+F6"), ALL)];
const NEW_APPLICATION_WINDOW: &[ShortcutBinding] = &[primary(
    chord(Key::N, true, true, true, "Ctrl+Shift+Alt+N"),
    DESKTOP,
)];
const HELP_CENTER: &[ShortcutBinding] = &[primary(chord(Key::F1, false, false, false, "F1"), ALL)];
/// A workspace's chords: Alt and its digit, and Command and its digit on a
/// Mac, where Option and a digit write a character. A Mac's browsers change
/// their tab on Command and a digit.
macro_rules! workspace_chords {
    ($($key:ident $digit:literal),*) => {
        [$(&[
            primary(
                chord(Key::$key, false, true, false, concat!("Alt+", $digit)),
                CommandPlatform::ALL_BUT_MAC,
            ),
            primary(
                chord(Key::$key, true, false, false, concat!("\u{2318}", $digit)),
                MAC,
            ),
        ]),*]
    };
}
/// Each workspace's chords, by its place on the rail: Alt+1 for the first,
/// down to Alt+8 for the last. A workspace's key is where the reader sees it.
const WORKSPACE_CHORDS: [&[ShortcutBinding]; Workspace::ALL.len()] = workspace_chords![
    Num1 "1", Num2 "2", Num3 "3", Num4 "4", Num5 "5", Num6 "6", Num7 "7", Num8 "8"
];

impl ShellCommand {
    /// Commands whose owning surface or dialog has no valid lifecycle without
    /// an open project. Keeping this boundary on the command itself prevents
    /// submenu and command-palette routes from bypassing the workspace gate.
    pub(crate) const fn requires_open_project(self) -> bool {
        matches!(
            self,
            Self::RevertActiveDocument
                | Self::CloseActiveDocument
                | Self::CloseOtherDocuments
                | Self::CloseAllDocuments
                | Self::ConfigurationSets
        )
    }

    pub(crate) const fn blocked_by_project_operation(self) -> bool {
        matches!(
            self,
            Self::RevertActiveDocument
                | Self::CloseActiveDocument
                | Self::CloseOtherDocuments
                | Self::CloseAllDocuments
                | Self::ConfigurationSets
        )
    }

    /// Whether the command opens, fills, gathers or lists windows beside the
    /// main one, or moves the plot into one or back: a browser shows one
    /// window, so it offers none of them.
    pub(crate) const fn needs_desktop_windows(self) -> bool {
        matches!(
            self,
            Self::NewApplicationWindow
                | Self::DetachDocument
                | Self::MoveDocumentToWindow
                | Self::ReattachDocument
                | Self::ConsolidateWindows
                | Self::MonitorRecovery
                | Self::PopOutPlot
                | Self::DockPlot
        )
    }

    pub(crate) const fn mutates_window_session(self) -> bool {
        matches!(
            self,
            Self::NewApplicationWindow
                | Self::DetachDocument
                | Self::MoveDocumentToWindow
                | Self::ReattachDocument
                | Self::ConsolidateWindows
                | Self::MonitorRecovery
        )
    }

    pub const fn palette_visible(self) -> bool {
        !matches!(
            self,
            Self::CommandPalette
                | Self::ToggleConsoleMaximized
                | Self::ClearConsole
                // The macOS Window menu's: a browser page has no window to
                // minimize or zoom, and Windows and Linux do it from the
                // title bar.
                | Self::MinimizeWindow
                | Self::ZoomWindow
        )
    }

    pub const fn shortcut_context(self) -> ShortcutContext {
        match self {
            Self::RepeatLastCommand => ShortcutContext::EngineeringCanvas,
            Self::ConfigurationSets => ShortcutContext::DesignWorkspace,
            _ => ShortcutContext::Global,
        }
    }

    pub const fn shortcut_bindings(self) -> &'static [ShortcutBinding] {
        match self {
            Self::OpenWorkspace(workspace) => WORKSPACE_CHORDS[workspace.rail_index()],
            Self::CloseActiveDocument => CLOSE_DOCUMENT,
            Self::Exit => EXIT,
            Self::MinimizeWindow => MINIMIZE_WINDOW,
            Self::RepeatLastCommand => REPEAT_LAST_COMMAND,
            Self::ToggleFullScreen => FULL_SCREEN,
            Self::ToggleNavigator => TOGGLE_NAVIGATOR,
            Self::ToggleInspector => TOGGLE_INSPECTOR,
            Self::ToggleConsole => TOGGLE_CONSOLE,
            Self::NewApplicationWindow => NEW_APPLICATION_WINDOW,
            Self::PreviousDocument => PREVIOUS_DOCUMENT,
            Self::NextDocument => NEXT_DOCUMENT,
            Self::NextPane => NEXT_PANE,
            Self::PreviousPane => PREVIOUS_PANE,
            Self::HelpCenter => HELP_CENTER,
            Self::ConfigurationSets => NONE,
            Self::CommandPalette => COMMAND_PALETTE,
            _ => NONE,
        }
    }

    /// Immutable factory binding label for registry contract tests and
    /// recovery diagnostics. Product UI must use `ShortcutPreferences`.
    #[cfg(test)]
    pub fn default_shortcut_label(self, platform: CommandPlatform) -> &'static str {
        self.shortcut_bindings()
            .iter()
            .find(|binding| binding.supports(platform))
            .map_or("", |binding| binding.chord.label)
    }

    pub fn availability(self, app: &RSpiceApp) -> CommandAvailability {
        if cfg!(target_arch = "wasm32") && self.needs_desktop_windows() {
            return CommandAvailability::Hidden;
        }
        if let Some(reason) = held_back(self.declared_spec().flags, &app.state.platform) {
            return CommandAvailability::Disabled(reason);
        }
        if self.mutates_window_session() && app.state.application_modal_open() {
            return CommandAvailability::Disabled(
                "finish or cancel the active application dialog before changing window ownership",
            );
        }
        if self.is_enabled(app) {
            return CommandAvailability::Available;
        }
        let reason = match self {
            Self::OpenWorkspace(workspace) if workspace != Workspace::Project => {
                "no project is open"
            }
            Self::RevertActiveDocument
                if app.state.model.simulation.execution.has_active_execution() =>
            {
                "a simulation is running; stop it before reverting the document"
            }
            Self::RevertActiveDocument => "active document has no changes to revert",
            Self::CloseActiveDocument if app.state.workbench.workspace == Workspace::Results => {
                "the run's tab never closes"
            }
            Self::CloseActiveDocument => "no closable document is active",
            Self::DetachDocument => "no active document is available to detach",
            Self::MoveDocumentToWindow => {
                "create another application window before moving this document"
            }
            Self::ReattachDocument => "the active document is already in the main window",
            Self::ConsolidateWindows => "there are no detached application windows",
            Self::MonitorRecovery => "there are no secondary application windows to recover",
            Self::PopOutPlot if app.state.workbench.plot_in_window() => {
                "the plot is in its own window"
            }
            Self::PopOutPlot if !app.state.workbench.plots_in_dock() => {
                "open Design, Netlist, or Simulate"
            }
            Self::PopOutPlot => "no retained result dataset is available",
            Self::DockPlot => "the plot is in the dock",
            Self::ConfigurationSets => "open a project",
            Self::RepeatLastCommand if app.state.workbench.last_repeatable_command.is_none() => {
                "no placement or edit has run yet"
            }
            Self::CloseOtherDocuments => "no other closable document is open",
            Self::CloseAllDocuments => "no closable document is open",
            Self::PreviousDocument | Self::NextDocument => "only one document is open",
            _ => "command is unavailable in this context",
        };
        CommandAvailability::Disabled(reason)
    }

    pub fn primary_is_reserved_on(self, platform: CommandPlatform) -> bool {
        platform.has_browser_reserved_primary()
            && matches!(
                self,
                Self::CloseActiveDocument | Self::ToggleFullScreen | Self::ToggleConsole
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_app_code::workbench::code::commands::SourceCommand;
    use rspice_app_design::workbench::design::commands::DesignCommand;
    use rspice_app_results::workbench::documents::result_document::ResultViewer;
    use rspice_app_results::workbench::results::commands::ResultsCommand;
    use rspice_app_simulate::workbench::simulate::commands::SimulateCommand;
    use rspice_app_state::state::VerificationPage;
    use rspice_app_state::state::command_catalog::{CommandCatalog, CommandKey};
    use rspice_app_workbench::workbench::framework::command_registry::CommandFlags;

    fn binding_owners(chord: ShortcutChord, platform: CommandPlatform) -> Vec<ShellCommand> {
        crate::workbench::commands::vocabulary::ShellCommand::ALL
            .iter()
            .copied()
            .filter(|command| {
                command
                    .shortcut_bindings()
                    .iter()
                    .any(|binding| binding.chord == chord && binding.supports(platform))
            })
            .collect()
    }

    /// What a profile on `platform` shows as the chord of `bindings`.
    fn label(bindings: &[ShortcutBinding], platform: CommandPlatform) -> &'static str {
        bindings
            .iter()
            .find(|binding| binding.supports(platform))
            .map_or("", |binding| binding.chord.label)
    }

    /// Every command the registry orders, the shell's and the features',
    /// that binds `chord` on `platform`, in the registry's order.
    fn ordered_binding_owners(chord: ShortcutChord, platform: CommandPlatform) -> Vec<CommandKey> {
        crate::workbench::commands::vocabulary::command_registry()
            .ordered()
            .filter(|spec| {
                spec.bindings
                    .iter()
                    .any(|binding| binding.chord == chord && binding.supports(platform))
            })
            .map(|spec| spec.key)
            .collect()
    }

    #[test]
    fn workspace_surface_shortcuts_have_one_canonical_owner() {
        assert!(
            crate::workbench::commands::vocabulary::CommandRegistry
                .default_bindings(ResultsCommand::ResultViewer(ResultViewer::Waves).key())
                .is_empty()
        );
        assert!(
            crate::workbench::commands::vocabulary::CommandRegistry
                .default_bindings(SimulateCommand::Verify(VerificationPage::MonteCarlo).key())
                .is_empty()
        );
    }

    /// A workspace's chord is its place on the rail, Alt+1 for the first
    /// down to Alt+8 for the last and Command and the digit on a Mac, and no
    /// other command binds it.
    #[test]
    fn each_workspace_chord_is_its_place_on_the_rail() {
        for platform in CommandPlatform::ALL {
            let modifier = if platform == CommandPlatform::Mac {
                "\u{2318}"
            } else {
                "Alt+"
            };
            for (index, workspace) in Workspace::ALL.into_iter().enumerate() {
                let command = ShellCommand::OpenWorkspace(workspace);
                assert_eq!(
                    command.default_shortcut_label(platform),
                    format!("{modifier}{}", index + 1),
                    "{workspace:?} on {platform:?}"
                );
                let binding = command
                    .shortcut_bindings()
                    .iter()
                    .find(|binding| binding.supports(platform))
                    .expect("a workspace has a key everywhere");
                assert_eq!(
                    binding_owners(binding.chord, platform),
                    vec![command],
                    "{workspace:?} on {platform:?}"
                );
            }
        }
    }

    #[test]
    fn exit_shortcut_is_unambiguous_and_desktop_only() {
        assert_eq!(
            binding_owners(EXIT[0].chord, CommandPlatform::Desktop),
            vec![ShellCommand::Exit]
        );
        assert_eq!(
            ShellCommand::Exit.default_shortcut_label(CommandPlatform::Desktop),
            "Alt+F4"
        );
        assert_eq!(
            ShellCommand::Exit.default_shortcut_label(CommandPlatform::Mac),
            "\u{2318}Q"
        );

        for platform in [
            CommandPlatform::Browser,
            CommandPlatform::MacBrowser,
            CommandPlatform::Tablet,
            CommandPlatform::Phone,
        ] {
            assert!(binding_owners(EXIT[0].chord, platform).is_empty());
            assert_eq!(ShellCommand::Exit.default_shortcut_label(platform), "");
        }
    }

    /// F2 renames whatever the focused surface holds: the schematic selection
    /// on a canvas, the symbol under the caret in a source editor. The two
    /// owners live in contexts that can never be active together.
    #[test]
    fn rename_shortcut_is_unambiguous_and_desktop_browser_only() {
        let rename = DesignCommand::RenameSelection.declared_spec();
        let rename_symbol = SourceCommand::RenameSymbol.declared_spec();
        for platform in [CommandPlatform::Desktop, CommandPlatform::Browser] {
            assert_eq!(
                ordered_binding_owners(rename.bindings[0].chord, platform),
                vec![rename.key, rename_symbol.key]
            );
            assert!(
                !rspice_app_state::state::shortcuts::shortcut_contexts_overlap(
                    rename.context,
                    rename_symbol.context,
                )
            );
            assert_eq!(label(rename_symbol.bindings, platform), "F2");
            assert_eq!(label(rename.bindings, platform), "F2");
        }
        for platform in [CommandPlatform::Tablet, CommandPlatform::Phone] {
            assert!(ordered_binding_owners(rename.bindings[0].chord, platform).is_empty());
            assert_eq!(label(rename.bindings, platform), "");
        }
        assert_eq!(rename.context, ShortcutContext::EditContext);
    }

    #[test]
    fn symbol_tool_defaults_are_complete_portable_and_view_scoped() {
        for (command, chord) in [
            (DesignCommand::SymbolPinTool, "P"),
            (DesignCommand::SymbolPolylineTool, "L"),
            (DesignCommand::SymbolRectangleTool, "R"),
            (DesignCommand::SymbolCircleTool, "C"),
            (DesignCommand::SymbolArcTool, "A"),
            (DesignCommand::SymbolPolygonTool, "Shift+L"),
            (DesignCommand::SymbolTextTool, "T"),
        ] {
            let spec = command.declared_spec();
            assert_eq!(spec.context, ShortcutContext::SymbolCanvas);
            for platform in CommandPlatform::ALL {
                assert_eq!(label(spec.bindings, platform), chord);
            }
        }

        for command in [
            DesignCommand::PlaceProbe,
            DesignCommand::PlaceWire,
            DesignCommand::PlaceBus,
            DesignCommand::PlaceBusTap,
            DesignCommand::PlaceJunction,
            DesignCommand::PlaceNoConnect,
        ] {
            assert_eq!(
                command.declared_spec().context,
                ShortcutContext::EngineeringCanvas,
                "{command:?}"
            );
        }
        for platform in CommandPlatform::ALL {
            for (command, chord) in [
                (DesignCommand::PlaceBus, "B"),
                (DesignCommand::PlaceBusTap, "T"),
                (DesignCommand::PlaceJunction, "J"),
                (DesignCommand::PlaceNoConnect, "X"),
            ] {
                assert_eq!(label(command.declared_spec().bindings, platform), chord);
            }
        }
    }

    /// G is the grid, and the turns and flips act on the selection, in the
    /// symbol canvas as in the schematic one: one command owns each key.
    #[test]
    fn grid_turn_and_flip_keys_hold_in_every_drawing_canvas() {
        for (command, chord) in [
            (DesignCommand::CycleGrid, "G"),
            (DesignCommand::RotateSelection, "Ctrl+R"),
            (
                DesignCommand::RotateSelectionCounterClockwise,
                "Ctrl+Shift+R",
            ),
            (DesignCommand::MirrorSelectionHorizontal, "Ctrl+M"),
            (DesignCommand::MirrorSelectionVertical, "Ctrl+Shift+M"),
        ] {
            let spec = command.declared_spec();
            assert_eq!(spec.context, ShortcutContext::EditContext, "{command:?}");
            assert_eq!(
                label(spec.bindings, CommandPlatform::Desktop),
                chord,
                "{command:?}"
            );
        }
    }

    #[test]
    fn schematic_place_pin_is_shift_p_without_displacing_probe_or_symbol_pin() {
        let pin = DesignCommand::PlacePin.declared_spec();
        assert_eq!(pin.context, ShortcutContext::EngineeringCanvas);
        let probe = DesignCommand::PlaceProbe.declared_spec();
        assert_eq!(probe.context, ShortcutContext::EngineeringCanvas);
        assert_eq!(
            DesignCommand::SymbolPinTool.declared_spec().context,
            ShortcutContext::SymbolCanvas
        );

        for platform in CommandPlatform::ALL {
            assert_eq!(label(pin.bindings, platform), "Shift+P");
            assert_eq!(label(probe.bindings, platform), "P");
            assert_eq!(
                label(
                    DesignCommand::SymbolPinTool.declared_spec().bindings,
                    platform
                ),
                "P"
            );
            assert_eq!(
                ordered_binding_owners(pin.bindings[0].chord, platform),
                vec![pin.key]
            );
            assert_eq!(
                ordered_binding_owners(probe.bindings[0].chord, platform),
                vec![probe.key, DesignCommand::SymbolPinTool.key()]
            );
        }
    }

    #[test]
    fn schematic_place_text_is_shift_t_without_displacing_bus_tap() {
        let text = DesignCommand::PlaceText.declared_spec();
        let bus_tap = DesignCommand::PlaceBusTap.declared_spec();
        assert_eq!(text.context, ShortcutContext::EngineeringCanvas);
        assert_eq!(bus_tap.context, ShortcutContext::EngineeringCanvas);
        for platform in CommandPlatform::ALL {
            assert_eq!(label(text.bindings, platform), "Shift+T");
            assert_eq!(label(bus_tap.bindings, platform), "T");
            assert_eq!(
                ordered_binding_owners(text.bindings[0].chord, platform),
                vec![text.key]
            );
            assert_eq!(
                ordered_binding_owners(bus_tap.bindings[0].chord, platform),
                vec![bus_tap.key, DesignCommand::SymbolTextTool.key()]
            );
            assert_eq!(
                DesignCommand::SymbolTextTool.declared_spec().context,
                ShortcutContext::SymbolCanvas
            );
        }
    }

    #[test]
    fn move_selection_is_unmodified_m_on_every_drawing_canvas() {
        use rspice_app_results::workbench::results::commands::AtPointer;
        let spec = DesignCommand::MoveSelection.declared_spec();
        let point_marker = ResultsCommand::AtPointer(AtPointer::PointMarker).declared_spec();
        assert_eq!(spec.context, ShortcutContext::DrawingCanvas);
        for platform in CommandPlatform::ALL {
            assert_eq!(label(spec.bindings, platform), "M");
            assert_eq!(
                ordered_binding_owners(spec.bindings[0].chord, platform),
                vec![spec.key, point_marker.key]
            );
        }
        assert_eq!(point_marker.context, ShortcutContext::ResultsWorkspace);
    }

    #[test]
    fn stretch_selection_solely_owns_unmodified_s_on_every_drawing_canvas() {
        let spec = DesignCommand::StretchSelection.declared_spec();
        assert_eq!(spec.context, ShortcutContext::DrawingCanvas);
        assert!(
            DesignCommand::SelectTool
                .declared_spec()
                .bindings
                .is_empty()
        );
        for platform in CommandPlatform::ALL {
            assert_eq!(label(spec.bindings, platform), "S");
            assert_eq!(
                ordered_binding_owners(spec.bindings[0].chord, platform),
                vec![spec.key]
            );
        }
    }

    #[test]
    fn show_plot_owns_the_mockup_shortcut_on_every_platform() {
        let catalog = crate::workbench::commands::vocabulary::CommandRegistry;
        let split = ResultsCommand::ShowPlot.key();
        assert_eq!(catalog.context(split), Some(ShortcutContext::Global));
        for platform in CommandPlatform::ALL {
            let binding = catalog
                .default_bindings(split)
                .iter()
                .find(|binding| binding.supports(platform))
                .expect("Show plot is bound on every platform");
            assert_eq!(binding.chord.label, "Ctrl+\\");
            let owners = catalog
                .commands()
                .iter()
                .copied()
                .filter(|key| {
                    catalog.default_bindings(*key).iter().any(|candidate| {
                        candidate.chord == binding.chord && candidate.supports(platform)
                    })
                })
                .collect::<Vec<_>>();
            assert_eq!(owners, vec![split]);
        }
    }

    #[test]
    fn create_array_is_canvas_scoped_and_has_no_factory_shortcut() {
        let spec = DesignCommand::ArraySelection.declared_spec();
        assert_eq!(spec.context, ShortcutContext::EngineeringCanvas);
        assert!(spec.bindings.is_empty());
        for platform in CommandPlatform::ALL {
            assert_eq!(label(spec.bindings, platform), "");
        }
    }

    /// The connector declares no chord, so the palette seat and the toolbar
    /// are its whole reachability. A registry row that lost either would ship
    /// a command nobody can invoke.
    #[test]
    fn the_off_sheet_connector_is_reachable_without_a_chord_of_its_own() {
        let key = DesignCommand::PlaceOffSheetConnector.key();
        let spec = crate::workbench::commands::vocabulary::command_registry()
            .spec(key)
            .expect("the palette projects the registry, so an unlisted command has no seat");
        assert_eq!(key.as_str(), "place-off-sheet-connector");
        assert_eq!(spec.label, "Off-sheet connector");
        assert_eq!(spec.group, "Design");
        assert!(spec.flags.contains(CommandFlags::PALETTE_VISIBLE));
        assert!(spec.bindings.is_empty());
        assert_eq!(spec.context, ShortcutContext::EngineeringCanvas);
        assert!(!spec.flags.contains(CommandFlags::REQUIRES_OPEN_PROJECT));
        assert!(spec.flags.contains(CommandFlags::EDITS_ACTIVE_DOCUMENT));
    }

    /// Arming is what separates the two naming tools: they share one placement
    /// transaction, and only the armed tool tells it which label to publish.
    #[test]
    fn the_off_sheet_connector_arms_a_tool_the_label_command_does_not() {
        let mut app = RSpiceApp::test_instance();
        app.state.workbench.activate(Workspace::Design);
        app.state.open_project_session();
        assert!(app.command_key_enabled(DesignCommand::PlaceOffSheetConnector.key()));

        app.execute_command_key(DesignCommand::PlaceOffSheetConnector.key());
        assert_eq!(
            app.state.model.schematic.session.editor.tool,
            rspice_app_state::state::Tool::OffSheetConnector
        );

        app.execute_command_key(DesignCommand::PlaceLabel.key());
        assert_eq!(
            app.state.model.schematic.session.editor.tool,
            rspice_app_state::state::Tool::Label
        );
    }

    /// An open design holding a resistor `R1` and a ground symbol, which
    /// writes no card of its own, buffered as an edit on the canvas leaves
    /// them, and never shown on the Netlist page.
    fn app_with_two_instances() -> (RSpiceApp, u64, u64) {
        use rspice_app_state::state::{ComponentType, Point};

        let mut app = RSpiceApp::test_instance();
        app.state.workbench.workspace = Workspace::Design;
        app.state.open_project_session();
        app.state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .clear();

        let origin = Point::new(20, 20);
        let load_id = app
            .state
            .model
            .schematic
            .add_component(ComponentType::Resistor, origin);
        let ground_id = app
            .state
            .model
            .schematic
            .add_component(ComponentType::Ground, origin + Point::new(0, 40));
        if let Some(component) = app
            .state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .iter_mut()
            .find(|component| component.id == load_id)
        {
            component.name = "R1".to_owned();
        }
        app.state.sync_active_schematic_to_workspace();
        (app, load_id, ground_id)
    }

    /// The jump is reachable from the palette and carries no shortcut it would
    /// have to take from another command. A route offered only by a
    /// context-menu row cannot be bound or automated.
    #[test]
    fn show_in_netlist_is_one_discoverable_command() {
        let spec = SourceCommand::ShowInNetlist.declared_spec();
        assert!(
            crate::workbench::commands::vocabulary::command_registry()
                .order()
                .contains(&spec.key)
        );
        assert_eq!(spec.context, ShortcutContext::DesignWorkspace);
        assert!(spec.flags.contains(CommandFlags::PALETTE_VISIBLE));
        assert!(spec.bindings.is_empty());
    }

    /// Every disabled state names the thing that is missing, in the model's
    /// own wording, so the context-menu row, the inspector and the palette
    /// cannot explain the same block three different ways. A netlist that was
    /// never generated is not one of them: the jump generates it.
    #[test]
    fn show_in_netlist_reports_the_missing_precondition_rather_than_a_generic_block() {
        let (mut app, load_id, _) = app_with_two_instances();

        assert_eq!(
            app.command_availability(SourceCommand::ShowInNetlist.key()),
            CommandAvailability::Disabled("select one instance or one net")
        );

        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_component(load_id);
        assert!(
            app.state
                .model
                .netlist_artifacts
                .generated_document
                .is_none(),
            "the Netlist page never generated a deck"
        );
        assert_eq!(
            app.command_availability(SourceCommand::ShowInNetlist.key()),
            CommandAvailability::Available
        );

        // Outside a schematic there is no instance to locate at all, and
        // "select one instance" would send the engineer to the wrong place.
        app.state.workbench.workspace = Workspace::Results;
        assert_eq!(
            app.command_availability(SourceCommand::ShowInNetlist.key()),
            CommandAvailability::Disabled("open a schematic or testbench")
        );
    }

    /// Dispatch generates the deck, then moves the workspace, the document and
    /// the caret to the instance's card, and leaves the schematic selection
    /// where it was — the netlist navigator's reveal is what brings it back,
    /// and it reads that same selection.
    #[test]
    fn show_in_netlist_opens_the_generated_deck_without_moving_the_selection() {
        let (mut app, load_id, _) = app_with_two_instances();
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_component(load_id);

        app.execute_command_key(SourceCommand::ShowInNetlist.key());

        assert_eq!(app.state.workbench.workspace, Workspace::Netlist);
        assert_eq!(
            app.state.code.netlist.front.root_kind(),
            rspice_app_code::workbench::documents::netlist_document::NetlistRoot::Generated
        );
        let line = app
            .state
            .code
            .netlist
            .requested_line
            .expect("the caret is asked for the instance's card");
        assert_eq!(app.state.code.netlist.cursor_line, line - 1);
        let card = app
            .state
            .model
            .netlist_artifacts
            .generated_source
            .lines()
            .nth(line - 1)
            .unwrap_or_default()
            .to_owned();
        assert!(card.starts_with("R1 "), "the caret is on R1's card: {card}");
        assert_eq!(
            app.state.model.simulation.source.netlist_content,
            app.state.model.netlist_artifacts.generated_source
        );
        assert_eq!(
            app.state
                .model
                .schematic
                .session
                .editor
                .selection
                .single_component(),
            Some(load_id)
        );
    }

    /// An instance the deck writes no card for is refused when the jump is
    /// taken, with the locator's reason, and nothing moves.
    #[test]
    fn show_in_netlist_states_why_an_instance_without_a_card_cannot_be_shown() {
        let (mut app, _, ground_id) = app_with_two_instances();
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_component(ground_id);

        app.execute_command_key(SourceCommand::ShowInNetlist.key());

        assert_eq!(app.state.workbench.workspace, Workspace::Design);
        assert_eq!(
            app.state.raised_notices(),
            vec![(
                "Not shown in the netlist".to_owned(),
                "Cannot show the instance in the netlist: no netlist line for this instance."
                    .to_owned()
            )]
        );
    }
}
