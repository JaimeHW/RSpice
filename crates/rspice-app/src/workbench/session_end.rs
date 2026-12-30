//! The end of the computer's session: a shutdown, a restart or a log off.
//!
//! The system announces it to the window or the process, not as a request to
//! close, and may end RSpice right after. So the unsaved work and the layout
//! are written where the announcement arrives. On Windows RSpice then asks the
//! system to wait while there is something it would ask about at an exit, and
//! the system shows why; the user goes on or goes back there. Elsewhere the
//! request to end is followed once the work is written.

use std::cell::RefCell;
use std::rc::Rc;

use crate::workbench::RSpiceApp;

/// The application as eframe runs it, which the system's announcement also
/// reaches, between frames.
struct Hosted(Rc<RefCell<RSpiceApp>>);

/// The application, ready for eframe to run.
///
/// `link` is the page RSpice was started with. Other starts hand theirs to
/// this window while it runs.
pub fn hosted(cc: &eframe::CreationContext<'_>, link: Option<String>) -> Box<dyn eframe::App> {
    crate::workbench::dialog_owner::own_dialogs(cc);
    let app = RSpiceApp::new(cc);
    let links = app.cloud.publishing.web.links().clone();
    if let Some(link) = link {
        links.put(link);
    }
    #[cfg(target_os = "macos")]
    {
        let links = links.clone();
        super::start_link::mac::give_to(move |link| links.put(link));
    }
    if let Some(window) = &app.state.platform.open_window {
        window.take_links(move |link| links.put(link));
    }
    let app = Rc::new(RefCell::new(app));
    #[cfg(windows)]
    windows::listen(cc, &app);
    #[cfg(unix)]
    unix::listen(&cc.egui_ctx);
    Box::new(Hosted(app))
}

impl eframe::App for Hosted {
    #[cfg(unix)]
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(asked) = unix::asked_to_end() {
            let mut app = self.0.borrow_mut();
            if !app.state.shell.keep_typed_text {
                let _ = app.keep_for_session_end();
            }
            // Frames that never come, as of a hidden window, are not waited for.
            if app.state.shell.keep_typed_text && asked.elapsed().as_secs() < 1 {
                ctx.request_repaint();
                return;
            }
            std::process::exit(0);
        }
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        self.0.borrow_mut().raw_input_hook(ctx, raw_input);
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.0.borrow_mut().ui(ui, frame);
    }

    fn on_exit(&mut self) {
        self.0.borrow_mut().on_exit();
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.0.borrow_mut().save(storage);
    }

    fn auto_save_interval(&self) -> std::time::Duration {
        self.0.borrow().auto_save_interval()
    }
}

#[cfg(unix)]
mod unix {
    use std::sync::OnceLock;
    use std::time::Instant;

    static ASKED: OnceLock<Instant> = OnceLock::new();

    /// Take the request to end that a session sends when it ends. A second
    /// one ends RSpice at once, for when no frame comes to answer the first.
    pub(super) fn listen(ctx: &egui::Context) {
        let ctx = ctx.clone();
        if let Err(error) = ctrlc::set_handler(move || {
            if ASKED.set(Instant::now()).is_err() {
                std::process::exit(1);
            }
            ctx.request_repaint();
        }) {
            log::warn!("a request to end will not write the unsaved work first: {error}");
        }
    }

    pub(super) fn asked_to_end() -> Option<Instant> {
        ASKED.get().copied()
    }
}

#[cfg(windows)]
mod windows {
    use std::cell::RefCell;
    use std::rc::{Rc, Weak};

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::Shutdown::{
        ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy,
    };
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        WM_ENDSESSION, WM_NCDESTROY, WM_QUERYENDSESSION,
    };

    use crate::workbench::RSpiceApp;

    const SUBCLASS: usize = 1;

    thread_local! {
        static APP: RefCell<(Weak<RefCell<RSpiceApp>>, Option<egui::Context>)> =
            const { RefCell::new((Weak::new(), None)) };
    }

    pub(super) fn listen(cc: &eframe::CreationContext<'_>, app: &Rc<RefCell<RSpiceApp>>) {
        use winit::raw_window_handle::{HasWindowHandle as _, RawWindowHandle};

        let Ok(handle) = cc.window_handle() else {
            return;
        };
        if let RawWindowHandle::Win32(handle) = handle.as_raw() {
            listen_on(handle.hwnd.get() as HWND, app, &cc.egui_ctx);
        }
    }

    fn listen_on(window: HWND, app: &Rc<RefCell<RSpiceApp>>, ctx: &egui::Context) {
        APP.set((Rc::downgrade(app), Some(ctx.clone())));
        // SAFETY: the window is this thread's own, and the procedure is
        // removed as the window is destroyed.
        if unsafe { SetWindowSubclass(window, Some(on_message), SUBCLASS, 0) } == 0 {
            log::warn!("a shutdown will not write the unsaved work first");
        }
    }

    unsafe extern "system" fn on_message(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _subclass: usize,
        _data: usize,
    ) -> LRESULT {
        match message {
            WM_QUERYENDSESSION => {
                let Some(reason) = reason_to_wait() else {
                    return 1;
                };
                let reason = reason.encode_utf16().chain([0]).collect::<Vec<_>>();
                // SAFETY: this thread's own window, and a text that ends in zero.
                unsafe { ShutdownBlockReasonCreate(window, reason.as_ptr()) };
                0
            }
            WM_ENDSESSION => {
                // The user went back, or the session ends now, for which all
                // was written when it was announced.
                // SAFETY: this thread's own window.
                unsafe { ShutdownBlockReasonDestroy(window) };
                0
            }
            _ => {
                // SAFETY: the message as it came, passed on to the window.
                unsafe {
                    if message == WM_NCDESTROY {
                        RemoveWindowSubclass(window, Some(on_message), SUBCLASS);
                    }
                    DefSubclassProc(window, message, wparam, lparam)
                }
            }
        }
    }

    /// Write what an ended session would lose, and return why the system
    /// should wait. A dialog of the system's own, such as a file picker, holds
    /// the frame it was opened in: what the last autosave has is kept then.
    fn reason_to_wait() -> Option<String> {
        let (app, ctx) = APP.with_borrow(|(app, ctx)| (app.upgrade(), ctx.clone()));
        match app?.try_borrow_mut() {
            Ok(mut app) => {
                let reason = app.keep_for_session_end();
                // The field being typed in lets go in the frames that follow.
                if let Some(ctx) = ctx.filter(|_| app.state.shell.keep_typed_text) {
                    ctx.request_repaint();
                }
                reason
            }
            Err(_) => Some("RSpice has a dialog open.".to_owned()),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use rspice_app_state::state::{ComponentType, Point};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SendMessageW,
        };

        /// The announcement of a shutdown reaches a window with unsaved work:
        /// RSpice asks to wait, and the work is in an autosave already when
        /// the system ends it. With nothing unsaved it does not ask.
        #[test]
        fn a_shutdown_finds_the_unsaved_work_autosaved_and_waits_for_the_reader() {
            use rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir;

            let folder = unique_temp_dir("session-end");
            let settings = folder.join("settings");
            let file = folder.join("amp.rspiceproj");
            let app = Rc::new(RefCell::new(RSpiceApp::test_instance()));
            app.borrow_mut().state =
                crate::workbench::app_state::AppState::restore_from_folder(&settings);
            assert!(app.borrow_mut().state.save_project_to_path(&file));
            let class = "STATIC\0".encode_utf16().collect::<Vec<_>>();
            // SAFETY: a window of a class every process has, never shown.
            let window = unsafe {
                CreateWindowExW(
                    0,
                    class.as_ptr(),
                    std::ptr::null(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                )
            };
            assert!(!window.is_null());
            listen_on(window, &app, &egui::Context::default());
            // SAFETY: this thread's own window.
            let announced = |message, wparam| unsafe { SendMessageW(window, message, wparam, 0) };

            assert_eq!(announced(WM_QUERYENDSESSION, 0), 1, "nothing to ask about");
            app.borrow_mut()
                .state
                .model
                .schematic
                .with_undo("Place", |schematic| {
                    schematic.add_component(ComponentType::Capacitor, Point::new(40, 0));
                });
            assert_eq!(announced(WM_QUERYENDSESSION, 0), 0, "the system waits");
            let written = |app: &RSpiceApp| {
                app.state
                    .platform
                    .project_autosave
                    .written()
                    .iter()
                    .map(|autosave| autosave.checkpoint_id())
                    .collect::<Vec<_>>()
            };
            let autosaved = written(&app.borrow());
            assert_eq!(autosaved.len(), 1);
            assert!(settings.join("session.json").is_file());

            // The user goes back, and later shuts down after all.
            assert_eq!(announced(WM_ENDSESSION, 0), 0);
            assert_eq!(announced(WM_QUERYENDSESSION, 0), 0);
            assert_eq!(written(&app.borrow()), autosaved, "it is written once");
            {
                let _drawing = app.borrow_mut();
                assert_eq!(announced(WM_QUERYENDSESSION, 0), 0, "a dialog is open");
            }
            // SAFETY: this thread's own window.
            unsafe { DestroyWindow(window) };
            // The system ends RSpice: no exit runs.
            drop(app);

            let next = crate::workbench::app_state::AppState::restore_from_folder(&settings);
            assert!(
                matches!(
                    &next.platform.left_open,
                    Some(rspice_app_services::services::open_windows::LeftOpen::Open(path))
                        if path.ends_with("amp.rspiceproj")
                ),
                "{:?}",
                next.platform.left_open
            );
            drop(next);
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}
