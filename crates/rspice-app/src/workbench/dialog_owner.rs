//! The window a desktop dialog belongs to: the RSpice window in front as the
//! dialog opens, the main one or one torn out of it.

use std::rc::Rc;

use rspice_app_services::io::native_window::{
    DialogOwner, SystemFileDialog, SystemMessageDialog, set_dialog_owner,
};
use winit::raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawDisplayHandle,
    RawWindowHandle, WindowHandle,
};

/// Make every dialog of this thread belong to the window in front.
pub(crate) fn own_dialogs(cc: &eframe::CreationContext<'_>) {
    let (Ok(window), Ok(display)) = (cc.window_handle(), cc.display_handle()) else {
        return;
    };
    set_dialog_owner(Rc::new(FrontWindow {
        main: window.as_raw(),
        display: display.as_raw(),
    }));
}

/// RSpice's window in front, found as a dialog asks for it.
struct FrontWindow {
    main: RawWindowHandle,
    display: RawDisplayHandle,
}

impl DialogOwner for FrontWindow {
    fn own_file_dialog(&self, dialog: SystemFileDialog) -> SystemFileDialog {
        dialog.set_parent(self)
    }

    fn own_message_dialog(&self, dialog: SystemMessageDialog) -> SystemMessageDialog {
        dialog.set_parent(self)
    }
}

impl HasWindowHandle for FrontWindow {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let window = in_front(self.main).ok_or(HandleError::Unavailable)?;
        // SAFETY: the window stands, and it is this thread's own, so it stays
        // while the dialog that borrows it holds the thread.
        Ok(unsafe { WindowHandle::borrow_raw(window) })
    }
}

impl HasDisplayHandle for FrontWindow {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        // SAFETY: the display outlives the windows on it.
        Ok(unsafe { DisplayHandle::borrow_raw(self.display) })
    }
}

/// This thread's active window, or `main` while none is and it stands; `None`
/// leaves the dialog without a parent.
#[cfg(windows)]
fn in_front(main: RawWindowHandle) -> Option<RawWindowHandle> {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::IsWindow;

    let RawWindowHandle::Win32(mut window) = main else {
        return None;
    };
    // SAFETY: asks for one of this thread's own windows.
    if let Some(active) = std::num::NonZeroIsize::new(unsafe { GetActiveWindow() } as isize) {
        window.hwnd = active;
        return Some(window.into());
    }
    // SAFETY: a handle is only looked up, whether or not its window stands.
    let stands = unsafe { IsWindow(window.hwnd.get() as HWND) } != 0;
    stands.then_some(main)
}

/// The main window, which stands until RSpice ends: the other systems do not
/// say here which of its windows is in front.
#[cfg(not(windows))]
fn in_front(main: RawWindowHandle) -> Option<RawWindowHandle> {
    Some(main)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// A window that is gone leaves a dialog without a parent.
    #[test]
    fn a_dialog_does_not_belong_to_a_window_that_is_gone() {
        let gone = winit::raw_window_handle::Win32WindowHandle::new(
            std::num::NonZeroIsize::new(2).expect("not zero"),
        );
        assert_eq!(in_front(RawWindowHandle::Win32(gone)), None);
    }
}
