//! PWL (Piecewise Linear) Editor Module
//!
//! A property sheet's PWL points, drawn in the shared points table.

mod data;
mod render;
mod state;

pub use render::{PwlEditorResult, render_pwl_editor};
pub use state::PwlEditorState;
