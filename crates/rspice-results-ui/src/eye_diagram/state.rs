//! Eye diagram viewer state: the loaded eye, its measurements, and the mask.
//!
//! The sibling `view` module draws the density map and caches its texture on
//! `data_revision`; this module retains the measurements and local controls.

mod diagram;
mod settings;
mod timebase;

pub use diagram::EyeDiagramState;
pub use rspice_results::eye_fold::{EyeClockSignal, EyeFold, EyeTimebase, EyeTimebaseProvenance};
pub use rspice_results::eye_mask::{EyeMask, MaskFrame, MaskShape};
pub use settings::{EyeSettings, OPENING_RATES};
pub use timebase::{EyeTimebaseKey, parse_eye_timebase};

/// A signal an eye is folded from or triggered by, as the run saved it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EyeSignal {
    pub name: String,
    /// The unit its values are in; empty where nothing states one.
    pub unit: String,
}
