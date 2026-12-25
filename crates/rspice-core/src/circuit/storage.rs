//! Struct-of-Arrays device storage for circuit elements.
//!
//! These containers own the per-device state used by DC, AC, and transient
//! stamping. Keeping them here leaves `circuit::mod` focused on topology,
//! branch allocation, and whole-circuit orchestration.

use super::{NodeId, TwoTerminalStamp, project_two_terminal_voltage};
use crate::device::{
    Bjt, Diode, MatrixStamper, Mosfet, NonlinearConvergenceCriteria, SolutionDependentCapacitor,
    SolutionDependentCapacitorLinearization, Vdmos,
};
use crate::numerics::integration::{CompanionCoefficients, IntegrationMethod};
use crate::solver::{CscIndex, StaticMatrix, TripletMatrix};
use crate::{Complex64, Value};
use std::sync::{Arc, OnceLock, RwLock};
mod inductors;
mod nonlinear;
mod passive;
mod prescribed;
mod sources;

pub(crate) use inductors::DC_LOOP_RESISTANCE;
pub use inductors::{InductorIcMode, Inductors};
pub use nonlinear::Diodes;
pub(crate) use nonlinear::{
    B3SoiDds, B3SoiFds, B3SoiPds, Bjts, Bsim3v3s, Bsim4v8s, Mosfets, Vdmoses,
};
pub(crate) use passive::CapacitanceAtInstant;
pub(crate) use passive::SolutionDependentCapacitorSpec;
pub(crate) use passive::SolutionDependentCapacitorState;
pub use passive::{
    Capacitors, ResistorBranches, ResistorFlickerNoise, Resistors, ThermalResistorState,
};
pub(crate) use passive::{ResistorValues, SolutionDependentCompanionStep, ThermalUpdateError};
pub(crate) use prescribed::{PrescribedParts, capacitor_loop_sources};
pub use sources::{CurrentSources, PreparedSourceSpec, VoltageSources};
pub(crate) use sources::{
    PwlSnapshot, SourceExcitation, SourceStepLimits, SourceTimeBasis, SourceTimeSide, SteadyDrive,
    inline_pwl_points,
};
