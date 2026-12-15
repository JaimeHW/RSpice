//! Reusable stimuli, and the sources that follow them.
//!
//! A stimulus is a named waveform the project owns. A placed source either
//! drives what its own fields say or follows one stimulus by id; a follower
//! keeps what the source is (its resistances, capacitance, model) and reads
//! everything it drives from the stimulus, so an edit to a stimulus reaches
//! every source that follows it. [`library::StimulusLibrary::driven`] is the
//! one answer to what a source drives.
//!
//! Turning a stimulus into a line, a `SourceSpec` or a waveform is not here:
//! the line comes from the netlist generator in `rspice-simulation`, which
//! depends on this crate, so the library stays a value model.

pub mod defaults;
pub mod definition;
pub mod exchange;
pub mod follow;
pub mod library;
pub mod ownership;
pub mod resolved;
pub mod test_choice;
