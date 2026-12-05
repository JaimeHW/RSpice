//! The shortcut profile and library held to this build's command registry.
//!
//! A profile reads its command facts through a catalog and names no command,
//! so these cases, which check it against the commands this build ships,
//! live where the registry can be named.

use crate::workbench::commands::vocabulary::CommandRegistry;
use rspice_app_state::state::command_catalog::CommandCatalog;
use rspice_app_state::state::shortcuts::ShortcutPreferences;

#[test]
fn binding_count_is_expanded_across_supported_platforms() {
    let preferences = ShortcutPreferences::default();
    let expected: usize = CommandRegistry
        .commands()
        .iter()
        .copied()
        .flat_map(|command| preferences.resolved_bindings(&CommandRegistry, command))
        .map(|binding| binding.platforms().len())
        .sum();
    assert_eq!(
        preferences.audit(&CommandRegistry).binding_count(),
        expected
    );
}
