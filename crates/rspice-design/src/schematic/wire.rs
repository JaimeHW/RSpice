//! Committed conductors and exact segment geometry.

mod polyline;
mod segment;
mod through;

pub use polyline::{Wire, WireBridge};
pub use segment::{WireHitResult, WireSegment};
pub(crate) use through::WiresThrough;
