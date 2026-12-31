//! Tests that need the whole application.
//!
//! Each one observes a slice's behaviour through `AppState` or `RSpiceApp`,
//! which only the shell can construct, so it lives here rather than beside
//! the code it tests. One module per slice.

mod cloud;
mod code;
#[cfg(not(target_arch = "wasm32"))]
mod desktop_review;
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
#[cfg(not(target_arch = "wasm32"))]
mod publish;
// The browser jobs' clicks and keys through eframe's native test frame.
#[cfg(not(target_arch = "wasm32"))]
mod replay;
mod results;
mod run;
mod services;
mod settings;
mod sheets;
mod simulate;

/// Opening a project or its Models page starts an asynchronous disk check.
/// Let it finish before reading a file status or a missing-file notice.
#[cfg(not(target_arch = "wasm32"))]
fn settle_model_files(app: &mut crate::RSpiceApp) {
    let started = std::time::Instant::now();
    while app.state.model.follow_model_files_look() {
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "checking model files"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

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

/// Supply either a desktop path or a browser file's name and bytes through
/// the same dropped-file interface as the windowing integration.
fn drop_handle(
    path: impl Into<std::path::PathBuf>,
    bytes: Option<&[u8]>,
) -> egui::DroppedFileHandle {
    #[derive(Debug)]
    struct File {
        path: std::path::PathBuf,
        bytes: Option<Vec<u8>>,
    }

    impl egui::DroppedFile for File {
        fn path(&self) -> &std::path::Path {
            &self.path
        }

        #[cfg(not(target_arch = "wasm32"))]
        fn bytes(&self) -> Result<Vec<u8>, String> {
            self.bytes
                .clone()
                .ok_or_else(|| "read the native path".to_owned())
        }

        #[cfg(target_arch = "wasm32")]
        fn bytes_async(
            &self,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<u8>, String>> + '_>>
        {
            Box::pin(async {
                self.bytes
                    .clone()
                    .ok_or_else(|| "missing contents".to_owned())
            })
        }
    }

    std::sync::Arc::new(File {
        path: path.into(),
        bytes: bytes.map(<[u8]>::to_vec),
    })
}
