//! XSPICE Code Model Subsystem
//!
//! Provides mixed-signal simulation capabilities through code models.
//! This implementation follows the ngspice XSPICE specification.
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────┐
//! │                     XSPICE Subsystem                            │
//! ├─────────────────────────────────────────────────────────────────┤
//! │  CodeModelRegistry ─────► Built-in Models (slew, d_source...)   │
//! │         │                                                       │
//! │         ▼                                                       │
//! │  XspiceInstance ◄────── CmContext (runtime state)               │
//! │         │                                                       │
//! │         ▼                                                       │
//! │  Circuit Integration ──► Matrix Stamping + Event Queue         │
//! └─────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Code Model Types
//!
//! - **Analog Models**: Behavioral blocks (slew, delay, sine, etc.)
//! - **Digital Models**: Event-driven logic (gates, flip-flops, RAM)
//! - **A/D-D/A Bridges**: Interface converters between domains
//!
//! The models whose instances are always built as native elements (gain, pwl,
//! int and the like) are registered as declarations: see [`RegisteredModel`].
//!
//! # Usage
//!
//! ```ignore
//! use rspice_core::xspice::{CodeModelRegistry, XspiceInstance};
//!
//! // Create registry with built-in models
//! let mut registry = CodeModelRegistry::new();
//! registry.register_builtins();
//!
//! // Instantiate a code model
//! let model = registry.running("slew").unwrap();
//! let instance = XspiceInstance::new("A1", model, &ports, &params);
//! ```

mod context;
mod copy_on_write;
mod data_file;
mod declaration;
mod digital;
mod event;
#[doc(hidden)]
pub mod event_trace;
// The discrete-event scheduler kernel for the digital substrate.
//
// It lives here rather than under `engine` because of what the layering
// ratchet in `tests/contracts/module_layering.rs` permits: the kernel's payload is
// `EventValue`, which is this module's, and its consumers are this module's
// `instance` (rank 9) and `circuit::external_models` (rank 10). A kernel at
// `engine` (rank 12) would be an upward edge from both. Rank 9 is the only
// rank that can name `EventValue` and be named by everything that schedules.
pub mod event_scheduler;
mod instance;
// The XSPICE twelve-state values against IEEE 1364 strengths, for the nets and
// boundaries the native Verilog host shares with XSPICE.
#[cfg(feature = "veriloga")]
pub(crate) mod logic_map;
mod metadata;
mod rate_limit;
pub(crate) use rate_limit::{LentRateLimitIterates, RateLimitIterates, RateLimitLoan};
mod registry;
mod resource_transaction;
// Exact counters for the settle loop's dispatch and copy-on-write structures,
// read by the `engine::xspice_settle_ratchet` CI ratchet. Rank 9 because its
// writers are this module's `instance` and `event` (rank 9) and
// `circuit::external_models` (rank 10); a counter module above either would be
// an upward edge from both.
#[doc(hidden)]
pub mod settle_cost;
// The one statement of where inside an accepted analog step a voltage crossed
// a logic threshold. Read by the Xyce DIG code models and by the mixed
// Verilog-AMS interleave, which have no context type in common — hence a
// module of plain arithmetic rather than a method on either's state.
pub(crate) mod threshold_crossing;
mod traits;
// Native execution of digital IEEE 1364-2005 Verilog. Not a code model: it
// sits here because it is built on `event_scheduler`, and rank 9 is the only
// rank that can name the kernel without an upward edge. Its own module
// documentation makes the argument.
#[cfg(feature = "veriloga")]
pub mod verilog;

// Built-in code models
pub mod models;

/// Return registered virtual data-file contents for checkpoint provenance.
/// Native files are hashed as bytes by the checkpoint layer itself.
#[doc(hidden)]
pub fn checkpoint_virtual_data_file_contents(path: &str) -> Option<std::sync::Arc<str>> {
    data_file::read_to_string_with_stamp(path)
        .ok()
        .filter(|(_, stamp)| stamp.virtual_file)
        .map(|(contents, _)| contents)
}

/// How every converter instance elaboration inserts at an analog/event
/// boundary is named (`__rspice_auto_dac_3`). The deck never names one, so a
/// name with this prefix, or a branch or input of such an instance, is
/// plumbing: default output and diagnostics speak of the author's nets.
#[doc(hidden)]
pub const AUTO_BRIDGE_PREFIX: &str = "__rspice_auto_";

/// Whether `name` is an inserted converter or one of its branches or inputs.
#[doc(hidden)]
pub fn is_auto_bridge_name(name: &str) -> bool {
    name.get(..AUTO_BRIDGE_PREFIX.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(AUTO_BRIDGE_PREFIX))
}

// Re-export primary types
#[doc(hidden)]
pub use context::CmContextCheckpoint;
pub use context::{
    AnalogTransition, AnalogValue, AnalysisType, CallType, CmContext, EvaluationPhase,
};
#[doc(hidden)]
pub use data_file::native_input_candidates as data_file_input_candidates;
#[doc(hidden)]
pub use data_file::read_to_string as read_data_file_to_string;
#[doc(hidden)]
pub use data_file::read_to_string_limited as read_data_file_to_string_limited;
pub(crate) use data_file::registered_contents as registered_data_file;
pub use data_file::{register_data_file, register_data_file_with_limits, unregister_data_file};
pub(crate) use declaration::InstanceParameters;
pub use declaration::{CodeModelDeclaration, RegisteredModel};
pub use digital::{DigitalState, DigitalStrength, DigitalValue};
pub(crate) use event::EventNodeMap;
pub use event::EventValue;
#[doc(hidden)]
pub use event::checkpoint as event_checkpoint;
#[doc(hidden)]
pub use event::{
    EventLoads, SharedXspiceEventQueue, SharedXspiceEventValues, XspiceEventScheduler,
    XspiceEventValues,
};
pub(crate) use instance::EventSourceNodes;
#[doc(hidden)]
pub use instance::checkpoint as instance_checkpoint;
pub use instance::{AnalogInputConnection, DigitalPortConnection, PortConnection, XspiceInstance};
#[doc(hidden)]
pub use instance::{
    AnalogTransitionMap, CodeModelVectorParams, EvaluationRecovery, EventInputKind,
    SharedXspiceInstance, XspiceEventInputs, XspiceInstanceCheckpoint,
};
pub use registry::CodeModelRegistry;
pub(crate) use resource_transaction::{ResourceEntry, ResourceTransactionScope};
#[doc(hidden)]
pub use resource_transaction::{ResourceTransaction, TransactionalContextResource};
mod threshold;
pub(crate) use threshold::AnalogBandLaw;
#[cfg(feature = "veriloga")]
#[doc(hidden)]
pub use threshold::LocatedCrossing;
pub(crate) use threshold::ThresholdQuiet;
pub use threshold::{AnalogInputThreshold, AnalogThresholdBehavior};

pub use traits::{
    CmError, CmResult, CodeModel, DigitalWord, InputDataFileParameter, ParamSpec, ParamType,
    PortDirection, PortNoiseCurrent, PortSpec, PortType, UnknownOutput, WordCoding,
    XspiceCheckpointSupport, XspiceEventSource, XspiceEventState, XspiceEventTime,
    XspiceInputThreshold, XspicePeriodicSupport, XspiceRationalTransfer,
    XspiceSmallSignalDescriptor,
};
