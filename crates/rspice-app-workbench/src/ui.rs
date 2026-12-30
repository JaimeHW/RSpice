//! Application access to shared UI primitives and result plotting.

#[cfg(any(test, feature = "test-support"))]
pub use rspice_ui_kit::raster;
#[cfg(any(test, feature = "test-support"))]
pub use rspice_ui_kit::tokens::Direction;
pub use rspice_ui_kit::{Density, EngineeringCanvasTheme, Mode, Theme};
pub use rspice_ui_kit::{
    accessibility, arranged, icons, input, palette, panels, people, plot, theme, tokens, viewport,
    widgets,
};
