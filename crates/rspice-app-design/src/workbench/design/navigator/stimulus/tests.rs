//! What the Stimulus Library's browser is held to in tests.
//!
//! The uses a browser row counts and the inspector's Used by list are the
//! same walk of the same design, so a test of either opens the browser at the
//! size the workspace gives it.

/// The dock's own minimum, at the fit the workspace is held to.
pub const NAVIGATOR: egui::Vec2 = egui::vec2(228.0, 640.0);
