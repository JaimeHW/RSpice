//! Portable simulation progress vocabulary and worker wire status.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Current status of the simulation
#[derive(Debug, Clone, PartialEq, Default)]
pub enum SimulationStatus {
    /// No simulation running
    #[default]
    Idle,

    /// Parsing netlist
    Parsing,

    /// Building circuit matrix
    Building,

    /// Expanding the deck's subcircuit instances into the devices they hold
    Flattening,

    /// Building the circuit of `devices` flattened devices
    Preparing { devices: usize },

    /// DC operating point calculation
    DcOperatingPoint,

    /// DC sweep in progress
    DcSweep { source: String, progress: f32 },

    /// Transient analysis in progress
    Transient { time: f64, stop_time: f64 },

    /// A small-signal analysis over frequency in progress: the share of it
    /// solved, 0 to 1, or `None` for one the engine reports no share of.
    AcAnalysis { solved: Option<f32> },

    /// Noise analysis in progress, its share solved as for
    /// [`Self::AcAnalysis`].
    NoiseAnalysis { solved: Option<f32> },

    /// A Monte Carlo study solved in one go, `done` of its `trials` trials
    /// solved; no trials until it has read how many it draws.
    MonteCarlo { done: usize, trials: usize },

    /// Pole-zero analysis
    PoleZero,

    /// Sensitivity analysis
    Sensitivity,

    /// Post-processing results
    PostProcessing,

    /// Gathering the results once the analysis has run to its end: reading back what the run
    /// stored, its measurements and its spectra
    Finishing,

    /// Simulation completed successfully
    Completed { elapsed: Duration },

    /// Simulation was aborted by user
    Aborted { elapsed: Duration },
}

impl SimulationStatus {
    /// Get display name for the current status
    pub fn display_name(&self) -> &'static str {
        match self {
            SimulationStatus::Idle => "Idle",
            SimulationStatus::Parsing => "Parsing Netlist",
            SimulationStatus::Building => "Building Circuit",
            SimulationStatus::Flattening => "Flattening",
            SimulationStatus::Preparing { .. } => "Preparing",
            SimulationStatus::DcOperatingPoint => "DC Operating Point",
            SimulationStatus::DcSweep { .. } => "DC Sweep",
            SimulationStatus::Transient { .. } => "Transient Analysis",
            SimulationStatus::AcAnalysis { .. } => "AC Analysis",
            SimulationStatus::NoiseAnalysis { .. } => "Noise Analysis",
            SimulationStatus::MonteCarlo { .. } => "Monte Carlo",
            SimulationStatus::PoleZero => "Pole-Zero Analysis",
            SimulationStatus::Sensitivity => "Sensitivity Analysis",
            SimulationStatus::PostProcessing => "Post-Processing",
            SimulationStatus::Finishing => "Finishing",
            SimulationStatus::Completed { .. } => "Completed",
            SimulationStatus::Aborted { .. } => "Aborted",
        }
    }

    /// Get progress percentage (0.0 to 1.0) if applicable
    pub fn progress(&self) -> Option<f32> {
        match self {
            SimulationStatus::DcSweep { progress, .. } => Some(*progress),
            SimulationStatus::Transient { time, stop_time } => {
                if *stop_time > 0.0 {
                    Some((*time / *stop_time) as f32)
                } else {
                    None
                }
            }
            SimulationStatus::AcAnalysis { solved }
            | SimulationStatus::NoiseAnalysis { solved } => *solved,
            SimulationStatus::MonteCarlo { done, trials } => {
                (*trials > 0).then(|| (*done as f64 / *trials as f64) as f32)
            }
            // The analysis has run to its end; what is left is gathering its results.
            SimulationStatus::Finishing | SimulationStatus::Completed { .. } => Some(1.0),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum WorkerProgressStatus {
    Idle,
    Parsing,
    Building,
    Flattening,
    Preparing { devices: usize },
    DcOperatingPoint,
    DcSweep { source: String, progress: f32 },
    Transient { time: f64, stop_time: f64 },
    AcAnalysis { solved: Option<f32> },
    NoiseAnalysis { solved: Option<f32> },
    MonteCarlo { done: usize, trials: usize },
    PoleZero,
    Sensitivity,
    PostProcessing,
    Finishing,
    Completed,
    Aborted,
}

impl From<&SimulationStatus> for WorkerProgressStatus {
    fn from(value: &SimulationStatus) -> Self {
        match value {
            SimulationStatus::Idle => Self::Idle,
            SimulationStatus::Parsing => Self::Parsing,
            SimulationStatus::Building => Self::Building,
            SimulationStatus::Flattening => Self::Flattening,
            SimulationStatus::Preparing { devices } => Self::Preparing { devices: *devices },
            SimulationStatus::DcOperatingPoint => Self::DcOperatingPoint,
            SimulationStatus::DcSweep { source, progress } => Self::DcSweep {
                source: source.clone(),
                progress: *progress,
            },
            SimulationStatus::Transient { time, stop_time } => Self::Transient {
                time: *time,
                stop_time: *stop_time,
            },
            SimulationStatus::AcAnalysis { solved } => Self::AcAnalysis { solved: *solved },
            SimulationStatus::NoiseAnalysis { solved } => Self::NoiseAnalysis { solved: *solved },
            SimulationStatus::MonteCarlo { done, trials } => Self::MonteCarlo {
                done: *done,
                trials: *trials,
            },
            SimulationStatus::PoleZero => Self::PoleZero,
            SimulationStatus::Sensitivity => Self::Sensitivity,
            SimulationStatus::PostProcessing => Self::PostProcessing,
            SimulationStatus::Finishing => Self::Finishing,
            SimulationStatus::Completed { .. } => Self::Completed,
            SimulationStatus::Aborted { .. } => Self::Aborted,
        }
    }
}

impl From<WorkerProgressStatus> for SimulationStatus {
    fn from(value: WorkerProgressStatus) -> Self {
        match value {
            WorkerProgressStatus::Idle => Self::Idle,
            WorkerProgressStatus::Parsing => Self::Parsing,
            WorkerProgressStatus::Building => Self::Building,
            WorkerProgressStatus::Flattening => Self::Flattening,
            WorkerProgressStatus::Preparing { devices } => Self::Preparing { devices },
            WorkerProgressStatus::DcOperatingPoint => Self::DcOperatingPoint,
            WorkerProgressStatus::DcSweep { source, progress } => {
                Self::DcSweep { source, progress }
            }
            WorkerProgressStatus::Transient { time, stop_time } => {
                Self::Transient { time, stop_time }
            }
            WorkerProgressStatus::AcAnalysis { solved } => Self::AcAnalysis { solved },
            WorkerProgressStatus::NoiseAnalysis { solved } => Self::NoiseAnalysis { solved },
            WorkerProgressStatus::MonteCarlo { done, trials } => Self::MonteCarlo { done, trials },
            WorkerProgressStatus::PoleZero => Self::PoleZero,
            WorkerProgressStatus::Sensitivity => Self::Sensitivity,
            WorkerProgressStatus::PostProcessing => Self::PostProcessing,
            WorkerProgressStatus::Finishing => Self::Finishing,
            WorkerProgressStatus::Completed => Self::Completed {
                elapsed: std::time::Duration::ZERO,
            },
            WorkerProgressStatus::Aborted => Self::Aborted {
                elapsed: std::time::Duration::ZERO,
            },
        }
    }
}

/// Progress message sent across the browser worker boundary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerProgressSnapshot {
    pub id: u64,
    pub status: WorkerProgressStatus,
    pub progress: Option<f32>,
    pub elapsed_ms: u64,
}

impl WorkerProgressSnapshot {
    /// Capture the portable status and elapsed duration without retaining a
    /// host-specific live progress tracker in the wire contract.
    pub fn from_status(id: u64, status: &SimulationStatus, elapsed: Duration) -> Self {
        let elapsed_ms = elapsed.as_millis().min(u128::from(u64::MAX)) as u64;
        Self {
            id,
            status: WorkerProgressStatus::from(status),
            progress: status.progress(),
            elapsed_ms,
        }
    }
}
