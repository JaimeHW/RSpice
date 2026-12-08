//! Schematic component editor
//!
//! Schema-driven typed instance editing in the dedicated two-pane mockup shell.

mod render;
mod state;

/// Keeps an imported waveform file in the project's data folder by the same
/// rule the component editor uses for a picked file, so a file lands in the
/// same place whichever surface asked for it.
pub(crate) use render::keep_data_file;
pub use render::render_tabbed_property_dialog;
pub use state::{ComponentPropertyContext, ComponentPropertySession, TabbedPropertyDialogState};
