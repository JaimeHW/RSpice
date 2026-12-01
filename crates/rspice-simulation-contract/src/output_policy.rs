//! Persisted plan-owned output selection and retention policy.

/// Plan-level rule for choosing which simulation quantities enter retained
/// result datasets. This is intentionally separate from each output's save
/// policy: the mode chooses the set, while each output's Save tick controls how an
/// item in that set is sampled and stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum OutputSelectionMode {
    /// Every node voltage and source current the engine computes, at every
    /// level of the hierarchy, beside the plan's own outputs and probes.
    #[default]
    SaveAll,
    /// Only the plan's own outputs and the schematic's probes.
    ExplicitOnly,
}

impl OutputSelectionMode {
    pub const ALL: [Self; 2] = [Self::SaveAll, Self::ExplicitOnly];

    pub const fn label(self) -> &'static str {
        match self {
            Self::SaveAll => "Save all",
            Self::ExplicitOnly => "Selected only",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::SaveAll => "Every node voltage and source current, at every level",
            Self::ExplicitOnly => "Only the plan's outputs and schematic probes",
        }
    }
}

/// Which currents the engine keeps beside the node voltages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SavedCurrents {
    /// What the selection mode keeps: under "Save all", every source's and
    /// every two-terminal device's current; under "Selected only", the
    /// currents the plan's outputs read.
    #[default]
    Selected,
    /// Every source's current and no other device's.
    Sources,
    /// Every device terminal's current: a two-terminal device's, and each
    /// lead of a transistor.
    AllTerminals,
}

impl SavedCurrents {
    pub const ALL: [Self; 3] = [Self::Selected, Self::Sources, Self::AllTerminals];

    /// The choice as the Save menu names it under "Save all", where it
    /// applies, saying of what it keeps that it is currents.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Selected => "Source and two-terminal currents",
            Self::Sources => "Source currents only",
            Self::AllTerminals => "Every terminal current",
        }
    }
}

/// The precision a plan's waveforms are kept in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SavedPrecision {
    /// Every value as the engine computed it.
    #[default]
    Double,
    /// Each waveform value in single precision, as Spectre's `psfbinf`
    /// keeps them: half the bytes. The time axis stays double.
    Single,
}

impl SavedPrecision {
    pub const ALL: [Self; 2] = [Self::Double, Self::Single];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Double => "Double precision",
            Self::Single => "Single precision",
        }
    }
}

/// Plan-owned result delivery policy. These controls are part of the
/// executable plan rather than project-global UI preferences: switching a
/// plan switches the policy, and a prepared snapshot authenticates it. How
/// many runs are kept, and the disk one may take, are the project's: see
/// [`RunRetention`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimulationSavePolicy {
    /// How the plan chooses the quantities retained in each result dataset.
    #[serde(default)]
    pub output_selection_mode: OutputSelectionMode,
    /// Whether contracts requesting live delivery may open a live stream.
    pub live_streaming_enabled: bool,
    /// Whether accepted transient samples are retained as failure diagnostics
    /// if the final solve fails or is interrupted.
    pub retain_failure_diagnostics: bool,
    /// How many subcircuit levels below the top "Save all" keeps signals of:
    /// `Some(0)` keeps the top level alone, `None` every level. The signals
    /// the plan's outputs read are kept at any level. This and the choices
    /// after it shape "Save all"; "Selected only" keeps the outputs alone.
    #[serde(default)]
    pub levels: Option<u32>,
    /// Which currents the engine keeps.
    #[serde(default)]
    pub currents: SavedCurrents,
    /// Whether the engine keeps each device's power.
    #[serde(default)]
    pub power: bool,
    /// Whether the engine keeps each device's operating-point quantities
    /// (its terminal currents, conductances, capacitances and the rest) at
    /// every point.
    #[serde(default)]
    pub device_quantities: bool,
    /// The precision the engine keeps waveforms in.
    #[serde(default)]
    pub precision: SavedPrecision,
}

impl Default for SimulationSavePolicy {
    fn default() -> Self {
        Self {
            output_selection_mode: OutputSelectionMode::SaveAll,
            live_streaming_enabled: true,
            retain_failure_diagnostics: true,
            levels: None,
            currents: SavedCurrents::Selected,
            power: false,
            device_quantities: false,
            precision: SavedPrecision::Double,
        }
    }
}

impl SimulationSavePolicy {
    /// Whether a narrowing choice changes what "Save all" keeps: a depth, a
    /// choice of currents, power or device quantities.
    pub fn narrows(self) -> bool {
        self.levels.is_some()
            || self.currents != SavedCurrents::Selected
            || self.power
            || self.device_quantities
    }
}

/// What a project keeps of its runs: how many each plan keeps, and the disk
/// one run's saved outputs may take. Preferences give the default and the
/// Results run list sets the project's own, and every run is prepared under
/// it. A study document states its own or takes the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunRetention {
    /// Runs a plan keeps before the oldest is dropped. Baselines are always
    /// kept.
    pub runs_kept: usize,
    /// The disk one run's saved outputs may take. A run whose outputs are
    /// known to need more is refused before it starts; one that reaches it
    /// as it writes is stopped there.
    pub disk_per_run_bytes: u64,
}

impl RunRetention {
    /// The most runs a plan may keep.
    pub const MOST_RUNS_KEPT: usize = 10_000;

    /// What Preferences keep until someone says otherwise: 20 runs a plan,
    /// and 10 GiB a run.
    pub const DEFAULT: Self = Self {
        runs_kept: 20,
        disk_per_run_bytes: 10 * 1024 * 1024 * 1024,
    };
}
