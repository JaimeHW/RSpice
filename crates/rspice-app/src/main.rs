//! RSpice Application Entry Point
//!
//! Cross-platform entry point for RSpice UI.
//! Uses egui for commercial-grade GPU-accelerated rendering.

// The release program is a windowed one, so Windows opens no console beside it.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// =============================================================================
// Desktop Entry Point - Commercial-grade GPU-native UI
// =============================================================================

/// Decode the embedded brand PNG into an egui window icon (taskbar / alt-tab).
/// Embedded at compile time so the running app needs no icon file on disk;
/// returns `None` on any decode surprise so a bad asset never blocks startup.
#[cfg(not(target_arch = "wasm32"))]
fn load_window_icon() -> Option<egui::IconData> {
    const ICON_PNG: &[u8] = include_bytes!("../../../assets/brand/icon-256.png");

    let mut decoder = png::Decoder::new(std::io::Cursor::new(ICON_PNG));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;

    let rgba = match info.color_type {
        png::ColorType::Rgba => {
            buf.truncate(info.buffer_size());
            buf
        }
        png::ColorType::Rgb => buf[..info.buffer_size()]
            .chunks_exact(3)
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        _ => return None,
    };

    Some(egui::IconData {
        rgba,
        width: info.width,
        height: info.height,
    })
}

/// Point the Quit item of the application menu winit builds on macOS at
/// the main window's close.
///
/// That item, and ⌘Q with it, sends `terminate:`, which ends the process
/// without the window hearing a close request, so nothing asks about unsaved
/// work. Closing the window instead raises the close request the title-bar
/// close raises, which asks as File > Exit does. winit builds the menu before
/// the application is created, and the rest of it (Hide, Hide Others,
/// Services, ⌘H) stays as macOS has it.
#[cfg(target_os = "macos")]
fn quit_through_the_window_close(cc: &eframe::CreationContext<'_>) {
    use objc2::runtime::AnyObject;
    use objc2::{MainThreadMarker, sel};
    use objc2_app_kit::{NSApplication, NSView};
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Some(main_thread) = MainThreadMarker::new() else {
        return;
    };
    let Ok(handle) = cc.window_handle() else {
        return;
    };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return;
    };
    // SAFETY: eframe lends the root window's live NSView, on the main thread.
    let view: &NSView = unsafe { handle.ns_view.cast().as_ref() };
    let Some(window) = view.window() else {
        return;
    };
    let Some(menu) = NSApplication::sharedApplication(main_thread).mainMenu() else {
        return;
    };
    let Some(quit) = menu_item_sending(&menu, sel!(terminate:)) else {
        return;
    };
    let window: &AnyObject = &window;
    // SAFETY: AppKit's own menu item, changed on the main thread. It holds its
    // target weakly, and the root window lives until the application ends.
    unsafe {
        quit.setTarget(Some(window));
        quit.setAction(Some(sel!(performClose:)));
    }
}

/// The item of `menu`'s submenus whose action is `action`.
#[cfg(target_os = "macos")]
fn menu_item_sending(
    menu: &objc2_app_kit::NSMenu,
    action: objc2::runtime::Sel,
) -> Option<objc2::rc::Retained<objc2_app_kit::NSMenuItem>> {
    (0..menu.numberOfItems())
        .filter_map(|top| menu.itemAtIndex(top)?.submenu())
        .find_map(|submenu| {
            (0..submenu.numberOfItems())
                .filter_map(|index| submenu.itemAtIndex(index))
                .find(|item| item.action() == Some(action))
        })
}

/// Print to the console RSpice was started from, if it was started from one.
///
/// Windows gives a windowed program no console, so what it says would be lost
/// there. Attaching also points the standard streams at that console, even one
/// the caller sent to a file or a pipe: those are put back.
#[cfg(all(windows, not(debug_assertions)))]
fn attach_to_the_console_of_the_caller() {
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
        STD_OUTPUT_HANDLE, SetConsoleCtrlHandler, SetStdHandle,
    };

    // SAFETY: plain calls on this process's own console and streams, made
    // before any other thread starts.
    unsafe {
        let given = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
            .map(|stream| (stream, GetStdHandle(stream)));
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
            return;
        }
        for (stream, handle) in given {
            if !handle.is_null() {
                SetStdHandle(stream, handle);
            }
        }
        // The prompt is back while RSpice runs, so a Ctrl+C typed there is
        // meant for the command line and must not end RSpice.
        SetConsoleCtrlHandler(None, 1);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    #[cfg(all(windows, not(debug_assertions)))]
    attach_to_the_console_of_the_caller();

    let link = match rspice_app::start_link(std::env::args().skip(1)) {
        rspice_app::StartLink::Handed => return,
        rspice_app::StartLink::Open(link) => Some(link),
        rspice_app::StartLink::None => None,
    };
    #[cfg(target_os = "macos")]
    rspice_app::listen_for_links();

    // Keep RSpice diagnostics visible while suppressing routine GPU backend
    // probe warnings from normal desktop stderr — and carry what the engine
    // logs during a run into that run's Console, which is the only place a
    // windowed application's reader can see it.
    rspice_app::install_studio_logger();

    // Delete the results stores of runs whose RSpice ended without deleting them (a crash, a
    // kill). The sweep runs on a thread of its own and leaves every live process's stores.
    rspice_simulation::results_store::sweep_abandoned_stores();

    log::info!("Starting RSpice UI with egui (commercial-grade GPU rendering)...");

    // Open the installed font files while the window is created, on a worker
    // thread, so a script the embedded faces lack letters soon after a frame
    // first shows it.
    rspice_ui_kit::fonts::system::start(rspice_app_state::quantity::platform_display_languages());

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("RSpice - Circuit Simulator")
        .with_inner_size([1400.0, 900.0])
        .with_min_inner_size([800.0, 600.0]);
    if let Some(icon) = load_window_icon() {
        viewport = viewport.with_icon(std::sync::Arc::new(icon));
    }

    // Configure eframe options
    let options = eframe::NativeOptions {
        viewport,
        // egui anti-aliases analytically (feathered tessellation); hardware
        // MSAA would quadruple fill bandwidth for no visible gain.
        multisampling: 1,
        renderer: eframe::Renderer::Wgpu,
        wgpu_options: eframe::egui_wgpu::WgpuConfiguration {
            // One queued frame instead of wgpu's default two: a full frame
            // less input-to-photon latency while panning the canvas, with
            // vsync (AutoVsync) still pacing presentation. egui-wgpu 0.35
            // names this preset; it is the pair we set by hand before.
            surface: eframe::egui_wgpu::SurfaceConfig::LOW_LATENCY,
            ..Default::default()
        },
        ..Default::default()
    };

    // Launch the egui application
    if let Err(e) = eframe::run_native(
        "RSpice",
        options,
        Box::new(move |cc| {
            #[cfg(target_os = "macos")]
            quit_through_the_window_close(cc);
            Ok(rspice_app::hosted(cc, link))
        }),
    ) {
        log::error!("Failed to launch RSpice: {}", e);
        std::process::exit(1);
    }
}

// =============================================================================
// Web Entry Point — eframe WebRunner into the #rspice_canvas element
// =============================================================================

#[cfg(target_arch = "wasm32")]
const WEB_STARTUP_REQUIREMENT: &str = "A WebGPU-capable browser (current Chrome/Edge) is required.";

#[cfg(target_arch = "wasm32")]
fn set_web_startup_status(document: &web_sys::Document, message: &str) {
    // A startup alert replaces the loading controls and must stay visible.
    if let Some(status) = document.get_element_by_id("rspice_loading_status") {
        status.set_text_content(Some(message));
    }
}

#[cfg(target_arch = "wasm32")]
fn report_web_startup_error(document: Option<&web_sys::Document>, message: &str) {
    web_sys::console::error_1(&wasm_bindgen::JsValue::from_str(message));

    let Some(document) = document else {
        return;
    };
    let Some(loading) = document.get_element_by_id("rspice_loading") else {
        return;
    };

    let _ = loading.set_attribute("role", "alert");
    let _ = loading.set_attribute("aria-live", "assertive");
    loading.set_text_content(None);
    for text in [message, WEB_STARTUP_REQUIREMENT] {
        let Ok(paragraph) = document.create_element("p") else {
            return;
        };
        paragraph.set_class_name("err");
        paragraph.set_text_content(Some(text));
        let _ = loading.append_child(&paragraph);
    }
}

#[cfg(target_arch = "wasm32")]
fn main() {
    use eframe::wasm_bindgen::JsCast as _;

    let Some(window) = web_sys::window() else {
        return;
    };
    let Some(document) = window.document() else {
        report_web_startup_error(
            None,
            "RSpice failed to start: no browser document is available.",
        );
        return;
    };

    eframe::WebLogger::init(log::LevelFilter::Info).ok();

    let web_options = eframe::WebOptions::default();

    wasm_bindgen_futures::spawn_local(async move {
        let Some(canvas_element) = document.get_element_by_id("rspice_canvas") else {
            report_web_startup_error(
                Some(&document),
                "RSpice failed to start: the host page did not provide #rspice_canvas.",
            );
            return;
        };
        let Ok(canvas) = canvas_element.dyn_into::<web_sys::HtmlCanvasElement>() else {
            report_web_startup_error(
                Some(&document),
                "RSpice failed to start: #rspice_canvas is not a canvas element.",
            );
            return;
        };

        // The session's runs, and the autosave it names in place of its
        // project, are kept in the browser's durable records, which answer
        // later: they are read before the application starts.
        set_web_startup_status(&document, "Restoring your session…");
        rspice_app::read_browser_session(rspice_app::autosave_named_by_session()).await;

        set_web_startup_status(&document, "Starting WebGPU graphics…");
        let app_document = document.clone();
        let result = eframe::WebRunner::new()
            .start(
                canvas,
                web_options,
                Box::new(move |cc| {
                    set_web_startup_status(&app_document, "Opening the workspace…");
                    Ok(Box::new(rspice_app::RSpiceApp::new(cc)))
                }),
            )
            .await;

        // Hand off from the static loading overlay once egui owns the canvas.
        if let Some(loading) = document.get_element_by_id("rspice_loading") {
            match result {
                Ok(_) => loading.remove(),
                Err(e) => report_web_startup_error(
                    Some(&document),
                    &format!("RSpice failed to start: {e:?}"),
                ),
            }
        }
    });
}
