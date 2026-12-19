//! The status bar's platform segment: where the application is running.

/// Where the application runs, and its detail.
#[cfg(target_arch = "wasm32")]
pub(in crate::workbench) fn platform_label() -> (&'static str, String) {
    ("Browser", "WASM worker".to_owned())
}

/// Where the application runs, and its detail: the threads it computes on.
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::workbench) fn platform_label() -> (&'static str, String) {
    let threads = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    (
        "Desktop",
        format!("{threads} thread{}", if threads == 1 { "" } else { "s" }),
    )
}
