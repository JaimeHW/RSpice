//! Shared scalar arithmetic and extended-range frequency intermediates.

mod circular;
mod decimal;
mod phasor;
mod scalar;
mod scaled;

pub use circular::{IdtModOrigin, IdtModOriginCheckpoint};
pub use decimal::scaled_decimal;
#[doc(hidden)]
pub use phasor::Phasor;
pub use scalar::*;
#[doc(hidden)]
pub use scaled::ScaledValue;
