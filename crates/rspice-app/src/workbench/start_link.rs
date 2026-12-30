//! The link that the system starts RSpice with.

#[cfg(target_os = "macos")]
pub(crate) mod mac;

use rspice_app_services::services::open_windows::hand_link;
use rspice_app_settings::workbench::app_state::session::preferences_file::PreferencesStore;

/// What a start does about its link.
pub enum StartLink {
    /// It was started without one.
    None,
    /// This window opens it.
    Open(String),
    /// A window that runs opens it, and this start ends.
    Handed,
}

/// Look for a link to a published page among `arguments`, and hand it to the
/// window that runs.
pub fn start_link(mut arguments: impl Iterator<Item = String>) -> StartLink {
    let Some(link) = arguments.find(|argument| is_link(argument)) else {
        return StartLink::None;
    };
    let handed = match PreferencesStore::production() {
        Some(PreferencesStore::File(preferences)) => preferences
            .parent()
            .is_some_and(|folder| hand_link(folder, &link, let_come_to_front)),
        _ => false,
    };
    if handed {
        StartLink::Handed
    } else {
        StartLink::Open(link)
    }
}

fn is_link(argument: &str) -> bool {
    argument
        .get(..7)
        .is_some_and(|start| start.eq_ignore_ascii_case("rspice:"))
}

/// Windows lets a program come to the front only when the one in front allows
/// it, which is this one after the click on the link.
#[cfg(windows)]
fn let_come_to_front(process: u32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

    // SAFETY: a plain call that takes a number. When it fails, the window
    // only blinks in the taskbar.
    unsafe {
        AllowSetForegroundWindow(process);
    }
}

#[cfg(not(windows))]
fn let_come_to_front(_process: u32) {}
