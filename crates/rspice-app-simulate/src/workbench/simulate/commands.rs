//! The commands the simulate feature declares, as the registry lists them:
//! running and stopping the active plan, the run history, the preflight
//! checks, the plan manager, the analysis catalogue, the global solver
//! settings, the Simulate workspace's setup pages and the Verify workspace's
//! pages.
//!
//! What each command does is the feature's own; what it declares here is all
//! the shell's order, menus, palette and shortcut profile read of it.

use egui::Key;

use crate::state::command_catalog::{
    CommandKey, CommandPlatform, ShortcutBinding, ShortcutChord, ShortcutContext, ShortcutKind,
};
use crate::state::{SimulationPage, VerificationPage};
use crate::workbench::framework::command_registry::{CommandFlags, CommandOwner, CommandSpec, ids};
use rspice_simulation_contract::run_set::RunMode;

/// One command of the simulate feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimulateCommand {
    /// Run the active plan.
    Run,
    /// Stop the active run.
    Stop,
    /// Check the active test as Run would, without running it.
    Check,
    /// Run every ticked test of the tests list, one after another.
    RunEnabledTests,
    /// Open the analysis catalogue over whatever workspace the reader is on.
    ///
    /// The navigator's creating action, the empty analysis rail and the
    /// Simulate menu all arm the catalogue through this one command, so no
    /// route arms a modal that nothing draws.
    AddAnalysis,
    /// Add an empty test and open it with its name ready for typing, as the
    /// tests list's New test does.
    NewTest,
    /// Compare the open test with another of the project's tests.
    CompareTest,
    /// Write the open test's whole setup to a file.
    ExportSetup,
    /// Add a test from a setup file.
    ImportSetup,
    /// Make this mode what Run does with the open test.
    RunMode(RunMode),
    /// Open the Simulate workspace on one of its pages.
    Page(SimulationPage),
    /// Open the Verify workspace on one of its pages.
    Verify(VerificationPage),
}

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
// A Mac's function keys are the keyboard's own until fn is held, and macOS
// speaks on Command+F5, so there Run and its neighbours are on Return.
const RUN: &[ShortcutBinding] = &[
    primary(chord(Key::F5, false, false, false, "F5"), WINDOWS_AND_LINUX),
    primary(
        chord(Key::Enter, true, false, false, "\u{2318}\u{21A9}"),
        MAC,
    ),
    alternate(chord(Key::F5, false, false, false, "F5"), MAC),
    alternate(chord(Key::Enter, true, false, false, "Ctrl+Enter"), HOST),
];
// Run's key with Ctrl, as Run's browser chord with Alt: the check before a
// run sits beside the run.
const CHECK: &[ShortcutBinding] = &[
    primary(
        chord(Key::F5, true, false, false, "Ctrl+F5"),
        WINDOWS_AND_LINUX,
    ),
    primary(
        chord(Key::Enter, true, true, false, "\u{2325}\u{2318}\u{21A9}"),
        MAC,
    ),
    alternate(chord(Key::Enter, true, true, false, "Ctrl+Alt+Enter"), HOST),
];
// Run's key with Ctrl and Shift: every ticked test rather than the open one.
const RUN_ENABLED_TESTS: &[ShortcutBinding] = &[primary(
    chord(Key::F5, true, false, true, "Ctrl+Shift+F5"),
    DESKTOP,
)];
const STOP: &[ShortcutBinding] = &[
    primary(
        chord(Key::F5, false, false, true, "Shift+F5"),
        WINDOWS_AND_LINUX,
    ),
    primary(
        chord(Key::Enter, true, false, true, "\u{21E7}\u{2318}\u{21A9}"),
        MAC,
    ),
    alternate(chord(Key::F5, false, false, true, "\u{21E7}F5"), MAC),
    alternate(
        chord(Key::Enter, true, false, true, "Ctrl+Shift+Enter"),
        HOST,
    ),
];

impl SimulateCommand {
    /// Every command the registry lists, in the feature's own order.
    pub const ALL: [Self; 27] = [
        Self::Run,
        Self::RunEnabledTests,
        Self::Stop,
        Self::Check,
        Self::RunMode(RunMode::SweepsAndCorners),
        Self::RunMode(RunMode::MonteCarlo),
        Self::RunMode(RunMode::Optimization),
        Self::AddAnalysis,
        Self::NewTest,
        Self::CompareTest,
        Self::ExportSetup,
        Self::ImportSetup,
        Self::Page(SimulationPage::Analyses),
        Self::Page(SimulationPage::Excitations),
        Self::Page(SimulationPage::Variables),
        Self::Page(SimulationPage::Outputs),
        Self::Page(SimulationPage::RunSet),
        Self::Page(SimulationPage::MonteCarlo),
        Self::Page(SimulationPage::Optimization),
        Self::Page(SimulationPage::Models),
        Self::Page(SimulationPage::ConnectRules),
        Self::Page(SimulationPage::Solver),
        Self::Verify(VerificationPage::Specifications),
        Self::Verify(VerificationPage::Corners),
        Self::Verify(VerificationPage::MonteCarlo),
        Self::Verify(VerificationPage::Checks),
        Self::Verify(VerificationPage::Reference),
    ];

    /// The key a shortcut profile names this command by.
    pub const fn key(self) -> CommandKey {
        match self {
            Self::Run => ids::RUN_SIMULATION,
            Self::Stop => ids::STOP_SIMULATION,
            Self::Check => CommandKey::new("check"),
            Self::RunEnabledTests => CommandKey::new("run-enabled-tests"),
            Self::AddAnalysis => CommandKey::new("add-analysis"),
            Self::NewTest => CommandKey::new("new-test"),
            Self::CompareTest => CommandKey::new("compare-tests"),
            Self::ExportSetup => CommandKey::new("export-test-setup"),
            Self::ImportSetup => CommandKey::new("import-test-setup"),
            Self::RunMode(RunMode::SweepsAndCorners) => {
                CommandKey::new("run-mode-corners-and-sweeps")
            }
            Self::RunMode(RunMode::MonteCarlo) => CommandKey::new("run-mode-monte-carlo"),
            Self::RunMode(RunMode::Optimization) => CommandKey::new("run-mode-optimization"),
            Self::Page(SimulationPage::Analyses) => ids::SIMULATION_ANALYSES,
            Self::Page(SimulationPage::Excitations) => ids::SIMULATION_EXCITATIONS,
            Self::Page(SimulationPage::Variables) => CommandKey::new("simulation-variables"),
            Self::Page(SimulationPage::Outputs) => ids::SIMULATION_OUTPUTS,
            Self::Page(SimulationPage::RunSet) => CommandKey::new("simulation-run-set"),
            Self::Page(SimulationPage::MonteCarlo) => CommandKey::new("simulation-monte-carlo"),
            Self::Page(SimulationPage::Optimization) => CommandKey::new("simulation-optimization"),
            Self::Page(SimulationPage::Models) => CommandKey::new("simulation-models"),
            Self::Page(SimulationPage::ConnectRules) => CommandKey::new("simulation-connect-rules"),
            Self::Page(SimulationPage::Solver) => CommandKey::new("simulation-solver"),
            Self::Verify(VerificationPage::Specifications) => ids::VERIFY_SPECIFICATIONS,
            Self::Verify(VerificationPage::Corners) => CommandKey::new("verify-corners"),
            Self::Verify(VerificationPage::MonteCarlo) => CommandKey::new("verify-monte-carlo"),
            Self::Verify(VerificationPage::Checks) => CommandKey::new("verify-checks"),
            Self::Verify(VerificationPage::Reference) => CommandKey::new("verify-reference"),
        }
    }

    /// The command `key` names; `None` for a key the feature does not
    /// declare.
    pub fn from_key(key: CommandKey) -> Option<Self> {
        Self::ALL.into_iter().find(|command| command.key() == key)
    }

    /// What the command declares about itself. Every one is in the palette.
    /// Running and stopping act on whatever is open and keep the run chords,
    /// whose desktop key a browser keeps for itself; the run history needs
    /// no project either. Everything else needs an open project. Running,
    /// checking, the pages, the analysis catalogue and the
    /// solver options commit a pending inspector edit and the open Simulate
    /// field before they act.
    pub const fn declared_spec(self) -> CommandSpec {
        let palette = CommandFlags::PALETTE_VISIBLE;
        let commits = palette.with(CommandFlags::COMMITS_INSPECTOR_EDIT, true);
        let open = palette.with(CommandFlags::REQUIRES_OPEN_PROJECT, true);
        let navigates = open.with(CommandFlags::COMMITS_INSPECTOR_EDIT, true);
        let (label, group, flags, context, bindings) = match self {
            Self::Run => (
                "Run",
                "Simulate",
                commits
                    .with(CommandFlags::PRIMARY_RESERVED_BY_BROWSER, true)
                    .with(CommandFlags::STATES_ITS_REFUSAL, true),
                ShortcutContext::RunnableProject,
                RUN,
            ),
            // Its desktop chord is Run's with Ctrl and Shift, which no
            // browser keeps for itself.
            Self::RunEnabledTests => (
                "Run enabled tests",
                "Simulate",
                navigates,
                ShortcutContext::RunnableProject,
                RUN_ENABLED_TESTS,
            ),
            Self::Stop => (
                "Stop",
                "Simulate",
                palette.with(CommandFlags::PRIMARY_RESERVED_BY_BROWSER, true),
                ShortcutContext::RunnableProject,
                STOP,
            ),
            // Wherever Run runs, as Run is: the chip that states what it
            // found stands in every workspace's toolbar.
            Self::Check => (
                "Check",
                "Simulate",
                navigates.with(CommandFlags::PRIMARY_RESERVED_BY_BROWSER, true),
                ShortcutContext::RunnableProject,
                CHECK,
            ),
            Self::AddAnalysis => (
                "Add analysis\u{2026}",
                "Simulate",
                navigates,
                ShortcutContext::Global,
                NONE,
            ),
            // The tests list's own menu rows, on the open test.
            Self::NewTest => (
                "New test",
                "Simulate",
                navigates,
                ShortcutContext::Global,
                NONE,
            ),
            Self::CompareTest => (
                "Compare with\u{2026}",
                "Simulate",
                navigates,
                ShortcutContext::Global,
                NONE,
            ),
            Self::ExportSetup => (
                "Export setup\u{2026}",
                "Simulate",
                navigates,
                ShortcutContext::Global,
                NONE,
            ),
            Self::ImportSetup => (
                "Import setup\u{2026}",
                "Simulate",
                navigates,
                ShortcutContext::Global,
                NONE,
            ),
            // The run mode is a choice of three, each a command of its own
            // so the palette and a shortcut profile reach it; the toolbar's
            // run mode control and its menu run these.
            Self::RunMode(mode) => (
                match mode {
                    RunMode::SweepsAndCorners => "Run mode: Corners & sweeps",
                    RunMode::MonteCarlo => "Run mode: Monte Carlo",
                    RunMode::Optimization => "Run mode: Optimization",
                },
                "Simulate",
                navigates,
                ShortcutContext::Global,
                NONE,
            ),
            // Every page is addressable, the way the Project, Verify and
            // Models pages are, by the page's one name.
            Self::Page(page) => (
                page.label(),
                "Simulate",
                navigates,
                ShortcutContext::Global,
                NONE,
            ),
            Self::Verify(page) => (
                page.label(),
                "Verify",
                navigates,
                ShortcutContext::VerificationWorkspace,
                NONE,
            ),
        };
        CommandSpec {
            key: self.key(),
            label,
            group,
            flags,
            context,
            bindings,
            owner: CommandOwner::Simulate,
        }
    }
}
