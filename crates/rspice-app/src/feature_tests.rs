//! Tests that need the whole application.
//!
//! Each one observes a slice's behaviour through `AppState` or `RSpiceApp`,
//! which only the shell can construct, so it lives here rather than beside
//! the code it tests. One module per slice.

mod cloud;
mod code;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod desktop_review;
// Its tests run the whole frame through eframe's native test frame, and the
// browser runner runs no plain test.
#[cfg(not(target_arch = "wasm32"))]
mod design;
// An engineer's whole session at the window, one frame per event.
#[cfg(not(target_arch = "wasm32"))]
mod engineer;
mod framework;
mod hardcopy;
mod model;
mod models;
mod project;
// The browser jobs' clicks and keys through eframe's native test frame.
#[cfg(not(target_arch = "wasm32"))]
mod replay;
mod results;
mod run;
mod services;
mod settings;
mod sheets;
mod simulate;

/// A dock's header height at a desktop window: the document bar's, as the
/// shell lays it out. A test that draws a dock on its own passes it.
fn dock_header_height() -> f32 {
    rspice_app_workbench::workbench::layout::LayoutSpec::resolve(
        1_440.0,
        900.0,
        &Default::default(),
    )
    .document_bar_height
}
