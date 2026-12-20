//! Configuration File Support
//!
//! Handles loading and merging configuration from, in increasing priority:
//! 1. Default values
//! 2. User config (~/.config/rspice/config.toml, else ~/.rspicerc)
//! 3. Project config (./.rspicerc)
//! 4. Environment variables (RSPICE_*)
//! 5. Command-line arguments (highest priority)
//!
//! `--config <FILE>` replaces layers 2 and 3 with that single file.
//!
//! The resource limits start sized to this machine's memory, as the desktop
//! app sizes them: a deck runs if the machine can hold it. Each layer still
//! overrides any one of them. `--shipped-limits`, `RSPICE_SHIPPED_LIMITS=1`
//! or `shipped_limits = true` under `[resources]` starts them from the
//! engine's shipped limits instead, for a service running decks it did not
//! write.
//!
//! Scalar keys override; the `[paths]` lists accumulate across layers, so a
//! project file adds search directories rather than discarding the user's.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Configuration for the RSpice CLI
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[derive(Default)]
pub struct Config {
    /// Simulation settings
    pub simulation: SimulationConfig,

    /// Output settings
    pub output: OutputConfig,

    /// Path settings
    pub paths: PathConfig,

    /// Resource ceilings for untrusted and batch workloads
    pub resources: ResourceConfig,

    /// Files actually consumed while merging configuration, including aliases.
    #[serde(skip)]
    source_paths: Vec<PathBuf>,
    #[serde(skip)]
    pub(crate) source_digests: Vec<(PathBuf, rspice_vocabulary::product::ContentDigest)>,
    /// Avoid manufacturing a deck TEMP option for the built-in default.
    #[serde(skip)]
    pub(crate) temperature_supplied: bool,
    #[serde(skip)]
    pub(crate) isolated: bool,
}

/// Simulation-related configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SimulationConfig {
    /// Default temperature in Celsius
    pub temperature: f64,

    /// Maximum Newton-Raphson iterations
    pub max_iterations: usize,

    /// Convergence tolerance
    pub abstol: f64,

    /// Relative tolerance
    pub reltol: f64,

    /// Relative residual tolerance for equation convergence checks
    pub residual_reltol: f64,

    /// Minimum timestep for transient
    pub min_timestep: f64,

    /// Maximum timestep for transient. Unset, the `.TRAN` card and the
    /// dialect's rule own the ceiling, as in ngspice and Xyce.
    pub max_timestep: Option<f64>,

    /// Enable waveform compression by default
    pub compress_waveforms: bool,

    /// Compression tolerance
    pub compression_tolerance: f64,

    /// Convergence mode: "fast", "default", or "robust"
    pub convergence_mode: String,
}

/// Output-related configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OutputConfig {
    /// Default output format
    pub format: String,

    /// Show progress by default
    pub show_progress: bool,

    /// Default output directory (None = same as input)
    pub output_directory: Option<PathBuf>,
}

/// Path-related configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[derive(Default)]
pub struct PathConfig {
    /// Include paths for .include directives
    pub include_paths: Vec<PathBuf>,

    /// Model library paths
    pub library_paths: Vec<PathBuf>,

    /// Verilog-A header directories, relative to the file specifying them.
    pub veriloga_includes: Vec<PathBuf>,
}

/// Resource ceilings shared by ingestion, parsing, construction, and analyses.
/// Values are counts or bytes and can be lowered for service deployments.
///
/// [`Default`] is the engine's shipped limits; [`Config::load`] starts from
/// [`Self::for_machine`] unless the shipped limits are asked for.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ResourceConfig {
    /// Start from the engine's shipped limits rather than ones sized to this
    /// machine's memory: what a service running decks it did not write
    /// asks for. Read from the layers before any limit is.
    pub shipped_limits: bool,
    pub max_netlist_bytes: usize,
    pub max_netlist_lines: usize,
    pub max_expanded_source_bytes: usize,
    pub max_dependency_source_bytes: usize,
    pub max_external_data_bytes: usize,
    pub max_external_data_values: usize,
    pub max_shared_cache_bytes: usize,
    pub max_include_depth: usize,
    pub max_hierarchy_depth: usize,
    pub max_flattened_elements: usize,
    pub max_circuit_nodes: usize,
    pub max_matrix_unknowns: usize,
    pub max_result_values: usize,
    pub max_parallel_workers: usize,
    pub max_batch_runs: usize,
    /// The machine the limits were sized to, which sizes the limits no key
    /// names, such as the delay lines' histories, too.
    #[serde(skip)]
    machine: Option<rspice_simulation::execution::run_memory::MachineMemory>,
}

/// The values one batch result held in memory may hold. A run here writes its
/// results and exits, so it holds one result set rather than the workbench's
/// many; at about 24 bytes a value, 100M values bound one near 2.4 GB. A
/// transient is not held to it: its rows stream to its results store, which
/// the free disk bounds.
const BATCH_MAX_RESULT_VALUES: usize = 100_000_000;

impl Default for ResourceConfig {
    fn default() -> Self {
        Self::for_machine(None)
    }
}

impl ResourceConfig {
    /// The limits sized to `machine`, as the desktop app sizes a run of the
    /// reader's own deck; the engine's shipped limits with no machine.
    #[must_use]
    pub fn for_machine(
        machine: Option<rspice_simulation::execution::run_memory::MachineMemory>,
    ) -> Self {
        let limits = rspice_simulation::execution::run_memory::deck_limits(machine);
        Self {
            shipped_limits: machine.is_none(),
            machine,
            max_netlist_bytes: limits.max_netlist_bytes,
            max_netlist_lines: limits.max_netlist_lines,
            max_expanded_source_bytes: limits.max_expanded_source_bytes,
            max_dependency_source_bytes: limits.max_dependency_source_bytes,
            max_external_data_bytes: limits.max_external_data_bytes,
            max_external_data_values: limits.max_external_data_values,
            max_shared_cache_bytes: limits.max_shared_cache_bytes,
            max_include_depth: limits.max_include_depth,
            max_hierarchy_depth: limits.max_hierarchy_depth,
            max_flattened_elements: limits.max_flattened_elements,
            max_circuit_nodes: limits.max_circuit_nodes,
            max_matrix_unknowns: limits.max_matrix_unknowns,
            max_result_values: BATCH_MAX_RESULT_VALUES.max(limits.max_result_values),
            max_parallel_workers: limits.max_parallel_workers,
            max_batch_runs: limits.max_batch_runs,
        }
    }

    pub fn limits(&self) -> rspice_core::ResourceLimits {
        let mut limits = rspice_simulation::execution::run_memory::deck_limits(self.machine);
        limits.max_netlist_bytes = self.max_netlist_bytes;
        limits.max_netlist_lines = self.max_netlist_lines;
        limits.max_expanded_source_bytes = self.max_expanded_source_bytes;
        limits.max_dependency_source_bytes = self.max_dependency_source_bytes;
        limits.max_external_data_bytes = self.max_external_data_bytes;
        limits.max_external_data_values = self.max_external_data_values;
        limits.max_shared_cache_bytes = self.max_shared_cache_bytes;
        limits.max_include_depth = self.max_include_depth;
        limits.max_hierarchy_depth = self.max_hierarchy_depth;
        limits.max_flattened_elements = self.max_flattened_elements;
        limits.max_circuit_nodes = self.max_circuit_nodes;
        limits.max_matrix_unknowns = self.max_matrix_unknowns;
        limits.max_result_values = self.max_result_values;
        limits.max_parallel_workers = self.max_parallel_workers;
        limits.max_batch_runs = self.max_batch_runs;
        limits
    }
}

impl Default for SimulationConfig {
    fn default() -> Self {
        Self {
            temperature: 27.0,
            max_iterations: 50,
            abstol: 1e-12,
            reltol: 1e-3,
            residual_reltol: 1e-3,
            // Matches the engine's MIN_TIMESTEP: a deeper floor only lets
            // failing timepoints grind a thousand times longer through the
            // dt-cut ladder before the rescue machinery fires.
            min_timestep: 1e-12,
            max_timestep: None,
            compress_waveforms: false,
            compression_tolerance: 1e-4,
            convergence_mode: "default".to_string(),
        }
    }
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            format: "raw".to_string(),
            show_progress: false,
            output_directory: None,
        }
    }
}

/// One configuration file's contents: every field optional, so a layer
/// only overrides what it actually sets. This is what distinguishes
/// "explicitly set back to the default" from "not mentioned" — comparing
/// concrete values against defaults cannot.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ConfigLayer {
    simulation: SimulationLayer,
    output: OutputLayer,
    paths: PathConfig,
    resources: ResourceLayer,
    #[serde(skip)]
    source_paths: Vec<PathBuf>,
    #[serde(skip)]
    pub(crate) source_digests: Vec<(PathBuf, rspice_vocabulary::product::ContentDigest)>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SimulationLayer {
    temperature: Option<f64>,
    max_iterations: Option<usize>,
    abstol: Option<f64>,
    reltol: Option<f64>,
    residual_reltol: Option<f64>,
    min_timestep: Option<f64>,
    max_timestep: Option<f64>,
    compress_waveforms: Option<bool>,
    compression_tolerance: Option<f64>,
    convergence_mode: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct OutputLayer {
    format: Option<String>,
    show_progress: Option<bool>,
    output_directory: Option<PathBuf>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ResourceLayer {
    shipped_limits: Option<bool>,
    max_netlist_bytes: Option<usize>,
    max_netlist_lines: Option<usize>,
    max_expanded_source_bytes: Option<usize>,
    max_dependency_source_bytes: Option<usize>,
    max_external_data_bytes: Option<usize>,
    max_external_data_values: Option<usize>,
    max_shared_cache_bytes: Option<usize>,
    max_include_depth: Option<usize>,
    max_hierarchy_depth: Option<usize>,
    max_flattened_elements: Option<usize>,
    max_circuit_nodes: Option<usize>,
    max_matrix_unknowns: Option<usize>,
    max_result_values: Option<usize>,
    max_parallel_workers: Option<usize>,
    max_batch_runs: Option<usize>,
}

impl Config {
    pub(crate) fn source_paths(&self) -> impl Iterator<Item = &std::path::Path> {
        self.source_paths.iter().map(PathBuf::as_path)
    }

    /// Translate the validated frontend configuration into the engine's base
    /// configuration. Command-specific and netlist-specific overrides are
    /// applied after this shared boundary.
    pub(crate) fn core_simulation_config(&self) -> rspice_core::SimulationConfig {
        rspice_core::SimulationConfig {
            temperature: self.simulation.temperature + 273.15,
            max_iterations: self.simulation.max_iterations,
            min_timestep: self.simulation.min_timestep,
            max_timestep: self
                .simulation
                .max_timestep
                .unwrap_or(rspice_core::constants::MAX_TIMESTEP),
            tolerance: self.simulation.reltol,
            convergence_config: rspice_core::ConvergenceConfig {
                voltage_reltol: self.simulation.reltol,
                // SPICE tolerance semantics: ABSTOL bounds branch currents and
                // VNTOL bounds node voltages.
                voltage_abstol: 1e-6,
                current_abstol: self.simulation.abstol,
                residual_reltol: self.simulation.residual_reltol,
                ..rspice_core::ConvergencePreset::from_mode_name(&self.simulation.convergence_mode)
                    .unwrap_or(rspice_core::ConvergencePreset::Default)
                    .to_convergence_config()
            },
            resource_limits: self.resources.limits(),
            ..rspice_core::SimulationConfig::default()
        }
    }

    /// Load configuration from default locations
    ///
    /// Configuration is loaded in order of priority (lowest to highest):
    /// 1. Default values, the resource limits sized to this machine unless
    ///    `shipped_limits` asks for the engine's (see [`Self::with_layers`])
    /// 2. User config (~/.config/rspice/config.toml or ~/.rspicerc)
    /// 3. Project config (./.rspicerc)
    /// 4. Environment variables
    pub fn load(shipped_limits: bool) -> Result<Self, ConfigError> {
        let layers = [Self::load_user_layer()?, Self::load_project_layer()?];
        Self::with_layers(
            layers.into_iter().flatten().collect(),
            shipped_limits,
            rspice_simulation::execution::run_memory::machine_memory(),
        )
    }

    /// Use the same defaults and explicit layer without discovering user
    /// or working-directory files. The binary has already isolated the
    /// environment, including the solver's own variables.
    pub fn load_isolated(
        path: Option<&std::path::Path>,
        shipped_limits: bool,
    ) -> Result<Self, ConfigError> {
        let layers = path
            .map(Self::load_layer)
            .transpose()?
            .into_iter()
            .collect();
        let mut config = Self::with_layers(
            layers,
            shipped_limits,
            rspice_simulation::execution::run_memory::machine_memory(),
        )?;
        config.isolated = true;
        Ok(config)
    }

    /// Load configuration from a specific file (applied over defaults)
    pub fn load_file(path: &std::path::Path, shipped_limits: bool) -> Result<Self, ConfigError> {
        Self::with_layers(
            vec![Self::load_layer(path)?],
            shipped_limits,
            rspice_simulation::execution::run_memory::machine_memory(),
        )
    }

    /// `layers` over the defaults, and the environment over them. The
    /// resource limits start sized to `machine`, unless `--shipped-limits`
    /// (`shipped_limits`), `RSPICE_SHIPPED_LIMITS` or the last layer that
    /// says asks for the engine's shipped limits; each layer then overrides
    /// the limits it names either way.
    fn with_layers(
        layers: Vec<ConfigLayer>,
        shipped_limits: bool,
        machine: Option<rspice_simulation::execution::run_memory::MachineMemory>,
    ) -> Result<Self, ConfigError> {
        let shipped = match parse_bool_env("RSPICE_SHIPPED_LIMITS")? {
            _ if shipped_limits => true,
            Some(shipped) => shipped,
            None => layers
                .iter()
                .rev()
                .find_map(|layer| layer.resources.shipped_limits)
                .unwrap_or(false),
        };
        let mut config = Config {
            resources: ResourceConfig::for_machine(machine.filter(|_| !shipped)),
            ..Config::default()
        };
        for layer in layers {
            config.apply_layer(layer);
        }
        config.apply_env()?;
        config.validate()?;
        Ok(config)
    }

    fn load_layer(path: &std::path::Path) -> Result<ConfigLayer, ConfigError> {
        let content = std::fs::read_to_string(path).map_err(|e| ConfigError::IoError {
            path: path.to_path_buf(),
            source: e,
        })?;

        let mut layer: ConfigLayer =
            toml::from_str(&content).map_err(|e| ConfigError::ParseError {
                path: path.to_path_buf(),
                message: e.to_string(),
            })?;
        let absolute = std::path::absolute(path).map_err(|source| ConfigError::IoError {
            path: path.to_path_buf(),
            source,
        })?;
        if let Some(parent) = absolute.parent() {
            for root in &mut layer.paths.veriloga_includes {
                if root.is_relative() {
                    *root = parent.join(&*root);
                }
            }
        }
        if let Ok(canonical) = path.canonicalize()
            && canonical != absolute
        {
            layer.source_paths.push(canonical);
        }
        // The configuration layer was read before the run was dispatched.
        // Preserve the identity of those exact bytes, never a later replacement.
        use sha2::Digest as _;
        let digest = rspice_vocabulary::product::ContentDigest::from_bytes(
            sha2::Sha256::digest(content.as_bytes()).into(),
        );
        layer.source_digests.push((
            layer.source_paths.first().unwrap_or(&absolute).clone(),
            digest,
        ));
        layer.source_paths.push(absolute);
        Ok(layer)
    }

    /// Load user configuration from standard locations
    fn load_user_layer() -> Result<Option<ConfigLayer>, ConfigError> {
        if let Some(config_dir) = user_config_dir() {
            let config_path = config_dir.join("rspice").join("config.toml");
            if let Some(layer) = Self::load_optional_layer(&config_path)? {
                return Ok(Some(layer));
            }
        }

        if let Some(home) = user_home_dir() {
            let rc_path = home.join(".rspicerc");
            return Self::load_optional_layer(&rc_path);
        }

        Ok(None)
    }

    /// Load project configuration from current directory
    fn load_project_layer() -> Result<Option<ConfigLayer>, ConfigError> {
        Self::load_optional_layer(std::path::Path::new(".rspicerc"))
    }

    fn load_optional_layer(path: &std::path::Path) -> Result<Option<ConfigLayer>, ConfigError> {
        use std::io::ErrorKind::{NotADirectory, NotFound};
        // An optional candidate cannot exist under a regular file, e.g. when
        // $XDG_CONFIG_HOME/rspice is the executable. Follow an existing final
        // symlink in load_layer so a broken target still fails.
        match std::fs::symlink_metadata(path) {
            Ok(_) => Self::load_layer(path).map(Some),
            Err(error) if matches!(error.kind(), NotFound | NotADirectory) => Ok(None),
            Err(source) => Err(ConfigError::IoError {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    /// Apply one file layer; only the fields the file set are overridden.
    fn apply_layer(&mut self, layer: ConfigLayer) {
        self.source_paths.extend(layer.source_paths);
        self.source_digests.extend(layer.source_digests);
        let sim = layer.simulation;
        if let Some(v) = sim.temperature {
            self.simulation.temperature = v;
            self.temperature_supplied = true;
        }
        if let Some(v) = sim.max_iterations {
            self.simulation.max_iterations = v;
        }
        if let Some(v) = sim.abstol {
            self.simulation.abstol = v;
        }
        if let Some(v) = sim.reltol {
            self.simulation.reltol = v;
        }
        if let Some(v) = sim.residual_reltol {
            self.simulation.residual_reltol = v;
        }
        if let Some(v) = sim.min_timestep {
            self.simulation.min_timestep = v;
        }
        if let Some(v) = sim.max_timestep {
            self.simulation.max_timestep = Some(v);
        }
        if let Some(v) = sim.compress_waveforms {
            self.simulation.compress_waveforms = v;
        }
        if let Some(v) = sim.compression_tolerance {
            self.simulation.compression_tolerance = v;
        }
        if let Some(v) = sim.convergence_mode {
            self.simulation.convergence_mode = v;
        }

        let out = layer.output;
        if let Some(v) = out.format {
            self.output.format = v;
        }
        if let Some(v) = out.show_progress {
            self.output.show_progress = v;
        }
        if let Some(v) = out.output_directory {
            self.output.output_directory = Some(v);
        }

        self.paths.include_paths.extend(layer.paths.include_paths);
        self.paths.library_paths.extend(layer.paths.library_paths);
        self.paths
            .veriloga_includes
            .extend(layer.paths.veriloga_includes);

        let resources = layer.resources;
        if let Some(value) = resources.max_netlist_bytes {
            self.resources.max_netlist_bytes = value;
        }
        if let Some(value) = resources.max_netlist_lines {
            self.resources.max_netlist_lines = value;
        }
        if let Some(value) = resources.max_expanded_source_bytes {
            self.resources.max_expanded_source_bytes = value;
        }
        if let Some(value) = resources.max_dependency_source_bytes {
            self.resources.max_dependency_source_bytes = value;
        }
        if let Some(value) = resources.max_external_data_bytes {
            self.resources.max_external_data_bytes = value;
        }
        if let Some(value) = resources.max_external_data_values {
            self.resources.max_external_data_values = value;
        }
        if let Some(value) = resources.max_shared_cache_bytes {
            self.resources.max_shared_cache_bytes = value;
        }
        if let Some(value) = resources.max_include_depth {
            self.resources.max_include_depth = value;
        }
        if let Some(value) = resources.max_hierarchy_depth {
            self.resources.max_hierarchy_depth = value;
        }
        if let Some(value) = resources.max_flattened_elements {
            self.resources.max_flattened_elements = value;
        }
        if let Some(value) = resources.max_circuit_nodes {
            self.resources.max_circuit_nodes = value;
        }
        if let Some(value) = resources.max_matrix_unknowns {
            self.resources.max_matrix_unknowns = value;
        }
        if let Some(value) = resources.max_result_values {
            self.resources.max_result_values = value;
        }
        if let Some(value) = resources.max_parallel_workers {
            self.resources.max_parallel_workers = value;
        }
        if let Some(value) = resources.max_batch_runs {
            self.resources.max_batch_runs = value;
        }
    }

    /// Apply environment variable overrides
    fn apply_env(&mut self) -> Result<(), ConfigError> {
        if let Some(temp) = text_env("RSPICE_TEMPERATURE")? {
            let t = temp
                .parse::<f64>()
                .map_err(|e| ConfigError::EnvironmentError {
                    variable: "RSPICE_TEMPERATURE".to_string(),
                    value: temp.clone(),
                    message: e.to_string(),
                })?;
            if !t.is_finite() {
                return Err(ConfigError::EnvironmentError {
                    variable: "RSPICE_TEMPERATURE".to_string(),
                    value: temp,
                    message: "temperature must be finite".to_string(),
                });
            }
            self.simulation.temperature = t;
            self.temperature_supplied = true;
        }

        if let Some(format) = text_env("RSPICE_OUTPUT_FORMAT")? {
            self.output.format = format;
        }

        // Path lists use the platform separator (';' on Windows, ':' elsewhere)
        if let Some(includes) = std::env::var_os("RSPICE_INCLUDE_PATH") {
            self.paths
                .include_paths
                .extend(std::env::split_paths(&includes));
        }

        if let Some(libs) = std::env::var_os("RSPICE_LIBRARY_PATH") {
            self.paths
                .library_paths
                .extend(std::env::split_paths(&libs));
        }

        macro_rules! apply_resource_env {
            ($variable:literal, $field:ident) => {
                if let Some(value) = parse_usize_env($variable)? {
                    self.resources.$field = value;
                }
            };
        }
        apply_resource_env!("RSPICE_MAX_NETLIST_BYTES", max_netlist_bytes);
        apply_resource_env!("RSPICE_MAX_NETLIST_LINES", max_netlist_lines);
        apply_resource_env!(
            "RSPICE_MAX_EXPANDED_SOURCE_BYTES",
            max_expanded_source_bytes
        );
        apply_resource_env!(
            "RSPICE_MAX_DEPENDENCY_SOURCE_BYTES",
            max_dependency_source_bytes
        );
        apply_resource_env!("RSPICE_MAX_EXTERNAL_DATA_BYTES", max_external_data_bytes);
        apply_resource_env!("RSPICE_MAX_EXTERNAL_DATA_VALUES", max_external_data_values);
        apply_resource_env!("RSPICE_MAX_SHARED_CACHE_BYTES", max_shared_cache_bytes);
        apply_resource_env!("RSPICE_MAX_INCLUDE_DEPTH", max_include_depth);
        apply_resource_env!("RSPICE_MAX_HIERARCHY_DEPTH", max_hierarchy_depth);
        apply_resource_env!("RSPICE_MAX_FLATTENED_ELEMENTS", max_flattened_elements);
        apply_resource_env!("RSPICE_MAX_CIRCUIT_NODES", max_circuit_nodes);
        apply_resource_env!("RSPICE_MAX_MATRIX_UNKNOWNS", max_matrix_unknowns);
        apply_resource_env!("RSPICE_MAX_RESULT_VALUES", max_result_values);
        apply_resource_env!("RSPICE_MAX_PARALLEL_WORKERS", max_parallel_workers);
        apply_resource_env!("RSPICE_MAX_BATCH_RUNS", max_batch_runs);

        Ok(())
    }

    fn validate(&self) -> Result<(), ConfigError> {
        validate_celsius("simulation.temperature", self.simulation.temperature)?;
        validate_positive_usize("simulation.max_iterations", self.simulation.max_iterations)?;
        validate_positive("simulation.abstol", self.simulation.abstol)?;
        validate_positive("simulation.reltol", self.simulation.reltol)?;
        validate_positive(
            "simulation.residual_reltol",
            self.simulation.residual_reltol,
        )?;
        validate_positive("simulation.min_timestep", self.simulation.min_timestep)?;
        if let Some(max_timestep) = self.simulation.max_timestep {
            validate_positive("simulation.max_timestep", max_timestep)?;
            if self.simulation.min_timestep > max_timestep {
                return Err(ConfigError::InvalidValue {
                    field: "simulation.min_timestep".to_string(),
                    value: self.simulation.min_timestep.to_string(),
                    message: format!("must be <= simulation.max_timestep ({max_timestep})"),
                });
            }
        }
        validate_positive(
            "simulation.compression_tolerance",
            self.simulation.compression_tolerance,
        )?;
        if !matches!(
            self.simulation.convergence_mode.as_str(),
            "fast" | "default" | "robust"
        ) {
            return Err(ConfigError::InvalidValue {
                field: "simulation.convergence_mode".to_string(),
                value: self.simulation.convergence_mode.clone(),
                message: "must be one of fast, default, robust".to_string(),
            });
        }
        if !matches!(
            self.output.format.to_ascii_lowercase().as_str(),
            "raw" | "ascii" | "csv" | "json" | "tsv" | "hdf5" | "vcd"
        ) {
            return Err(ConfigError::InvalidValue {
                field: "output.format".to_string(),
                value: self.output.format.clone(),
                message: "must be one of raw, ascii, csv, json, tsv, hdf5, vcd".to_string(),
            });
        }
        Ok(())
    }
}

/// A Windows per-user directory an environment variable names, when absolute.
///
/// Resolving a known folder through the shell costs about 2 ms of every run's
/// start; the standard variables name the same directories.
fn windows_profile_dir(variable: &str) -> Option<std::path::PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    std::env::var_os(variable)
        .map(std::path::PathBuf::from)
        .filter(|dir| dir.is_absolute())
}

/// The per-user configuration directory.
fn user_config_dir() -> Option<std::path::PathBuf> {
    windows_profile_dir("APPDATA").or_else(dirs::config_dir)
}

/// The user's home directory.
fn user_home_dir() -> Option<std::path::PathBuf> {
    windows_profile_dir("USERPROFILE").or_else(dirs::home_dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::OutputFormat;
    use clap::ValueEnum;
    use rspice_simulation::execution::run_memory::{MachineMemory, deck_limits};

    /// On a workstation the limits start sized to its memory, as the app
    /// sizes a run; the switch, from the command line or a layer, starts
    /// them from the engine's shipped limits; and a key overrides its own
    /// limit either way.
    #[test]
    fn a_workstation_sizes_the_limits_and_the_switch_keeps_the_shipped_ones() {
        let gigabytes = 1024 * 1024 * 1024;
        let machine = MachineMemory {
            installed_bytes: 32 * gigabytes,
            free_bytes: 8 * gigabytes,
        };
        let shipped = rspice_core::ResourceLimits::default();
        let sized = Config::with_layers(Vec::new(), false, Some(machine)).unwrap();
        let limits = sized.resources.limits();
        assert_eq!(
            limits,
            deck_limits(Some(machine)).with(|limits| {
                limits.max_result_values = BATCH_MAX_RESULT_VALUES.max(limits.max_result_values);
            })
        );
        assert!(limits.max_netlist_bytes > 100 * 1024 * 1024, "{limits:?}");
        assert!(limits.max_flattened_elements > 1_230_000, "{limits:?}");
        assert!(!sized.resources.shipped_limits);

        let switched = Config::with_layers(Vec::new(), true, Some(machine)).unwrap();
        assert_eq!(
            switched.resources.limits(),
            Config::default().resources.limits()
        );
        assert_eq!(
            switched.resources.limits().max_netlist_bytes,
            shipped.max_netlist_bytes
        );
        assert!(switched.resources.shipped_limits);

        let layer: ConfigLayer =
            toml::from_str("[resources]\nshipped_limits = true\nmax_netlist_lines = 7\n").unwrap();
        let config = Config::with_layers(vec![layer], false, Some(machine)).unwrap();
        let limits = config.resources.limits();
        assert_eq!(limits.max_netlist_bytes, shipped.max_netlist_bytes);
        assert_eq!(limits.max_netlist_lines, 7);

        let layer: ConfigLayer = toml::from_str("[resources]\nmax_netlist_lines = 7\n").unwrap();
        let config = Config::with_layers(vec![layer], false, Some(machine)).unwrap();
        let limits = config.resources.limits();
        assert_eq!(limits.max_netlist_lines, 7);
        assert_eq!(
            limits.max_netlist_bytes,
            deck_limits(Some(machine)).max_netlist_bytes
        );
    }

    #[test]
    fn windows_profile_directories_come_from_absolute_environment_values() {
        // A real profile variable is absolute on Windows and is not read
        // elsewhere.
        assert_eq!(windows_profile_dir("RSPICE_NO_SUCH_VARIABLE"), None);
        if cfg!(windows) {
            let dir = windows_profile_dir("SystemRoot").expect("windows defines SystemRoot");
            assert!(dir.is_absolute());
            assert_eq!(
                windows_profile_dir("APPDATA").is_some(),
                user_config_dir().is_some()
            );
        } else {
            assert_eq!(windows_profile_dir("HOME"), None);
        }
    }

    #[test]
    fn a_batch_run_holds_a_gate_level_transient_with_every_vector_saved() {
        // ISCAS-85 c880 with wire parasitics: 14913 node voltages, 61 source
        // currents and 17404 resistor and capacitor currents at the 1011
        // points of `.tran 1ps 1ns`, plus the time axis. ngspice writes it.
        let values = (14_913 + 61 + 17_404 + 1) * 1_011;
        assert!(Config::default().resources.limits().max_result_values >= values);
    }

    #[test]
    fn convergence_policy_reaches_the_shared_engine_base_without_losing_tolerances() {
        use rspice_core::config::DampingStrategy;

        for (mode, stepping, arc_length, damping) in [
            ("fast", false, false, DampingStrategy::None),
            ("default", true, false, DampingStrategy::VoltageLimiting),
            ("robust", true, true, DampingStrategy::Combined),
        ] {
            let mut config = Config::default();
            config.simulation.convergence_mode = mode.into();
            config.simulation.reltol = 2e-4;
            config.simulation.abstol = 3e-13;
            config.simulation.residual_reltol = 4e-5;
            config.validate().expect("valid frontend configuration");

            // Health constructs its engine directly from this shared boundary.
            let engine = rspice_core::Engine::try_new(config.core_simulation_config())
                .expect("valid engine configuration");
            let policy = &engine.config().convergence_config;
            assert_eq!(policy.gmin_stepping, stepping, "{mode}");
            assert_eq!(policy.source_stepping, stepping, "{mode}");
            assert_eq!(policy.pseudo_transient, stepping, "{mode}");
            assert_eq!(policy.arc_length, arc_length, "{mode}");
            assert_eq!(policy.damping_strategy, damping, "{mode}");
            assert_eq!(engine.config().tolerance, 2e-4);
            assert_eq!(policy.voltage_reltol, 2e-4);
            assert_eq!(policy.voltage_abstol, 1e-6);
            assert_eq!(policy.current_abstol, 3e-13);
            assert_eq!(policy.residual_reltol, 4e-5);
        }
    }

    /// `output.format` and `-f` name the same set of formats.
    ///
    /// The validator lists its spellings literally, so it can only be checked
    /// against the enum clap parses `-f` with. Without this, a new format is
    /// reachable from the command line and refused from the config file — the
    /// shape a `--format vcd` run and a `format = "vcd"` config file diverged
    /// into while this was being written.
    #[test]
    fn the_config_accepts_exactly_the_formats_the_command_line_does() {
        for format in OutputFormat::value_variants() {
            let spelling = format
                .to_possible_value()
                .expect("every output format is selectable")
                .get_name()
                .to_string();
            let mut config = Config::default();
            config.output.format = spelling.clone();
            config
                .validate()
                .unwrap_or_else(|error| panic!("config refused '{spelling}': {error}"));
            assert_eq!(
                OutputFormat::from_str(&spelling, true).expect("clap parses its own spelling"),
                *format
            );
        }
    }

    #[test]
    fn an_unknown_output_format_is_refused_and_lists_the_ones_that_exist() {
        let mut config = Config::default();
        config.output.format = "fst".to_string();
        let error = config
            .validate()
            .expect_err("a format the CLI cannot write must be refused");
        let message = error.to_string();
        for spelling in OutputFormat::value_variants() {
            let spelling = spelling
                .to_possible_value()
                .expect("every output format is selectable");
            assert!(
                message.contains(spelling.get_name()),
                "the refusal must name '{}': {message}",
                spelling.get_name()
            );
        }
    }
}

/// A switch in the environment: `1`, `true`, `yes` or `on` set it, `0`,
/// `false`, `no` or `off` clear it, and anything else is refused.
fn parse_bool_env(variable: &str) -> Result<Option<bool>, ConfigError> {
    let Some(raw) = text_env(variable)? else {
        return Ok(None);
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(Some(true)),
        "0" | "false" | "no" | "off" | "" => Ok(Some(false)),
        _ => Err(ConfigError::EnvironmentError {
            variable: variable.to_owned(),
            value: raw,
            message: "must be 1 or 0, true or false".to_owned(),
        }),
    }
}

fn parse_usize_env(variable: &str) -> Result<Option<usize>, ConfigError> {
    let Some(raw) = text_env(variable)? else {
        return Ok(None);
    };
    raw.parse::<usize>()
        .map(Some)
        .map_err(|error| ConfigError::EnvironmentError {
            variable: variable.to_owned(),
            value: raw,
            message: error.to_string(),
        })
}

/// A present malformed value must not silently disable an override. Path-list
/// variables deliberately use `var_os` instead so native paths remain lossless.
pub(crate) fn text_env(variable: &str) -> Result<Option<String>, ConfigError> {
    match std::env::var(variable) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(value)) => Err(ConfigError::EnvironmentError {
            variable: variable.to_owned(),
            value: value.to_string_lossy().into_owned(),
            message: "must contain valid Unicode text".into(),
        }),
    }
}

fn validate_positive(field: &str, value: f64) -> Result<(), ConfigError> {
    if !value.is_finite() || value <= 0.0 {
        return Err(ConfigError::InvalidValue {
            field: field.to_string(),
            value: value.to_string(),
            message: "must be a positive finite number".to_string(),
        });
    }
    Ok(())
}

fn validate_positive_usize(field: &str, value: usize) -> Result<(), ConfigError> {
    if value == 0 {
        return Err(ConfigError::InvalidValue {
            field: field.to_string(),
            value: value.to_string(),
            message: "must be at least 1".to_string(),
        });
    }
    Ok(())
}

fn validate_celsius(field: &str, value: f64) -> Result<(), ConfigError> {
    if !value.is_finite() || value <= -273.15 {
        return Err(ConfigError::InvalidValue {
            field: field.to_string(),
            value: value.to_string(),
            message: "must be finite and above absolute zero".to_string(),
        });
    }
    Ok(())
}

/// Configuration loading errors
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("Failed to read config file {path}: {source}")]
    IoError {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("Failed to parse config file {path}: {message}")]
    ParseError { path: PathBuf, message: String },

    #[error("Invalid environment variable {variable}={value:?}: {message}")]
    EnvironmentError {
        variable: String,
        value: String,
        message: String,
    },

    #[error("Invalid config value {field}={value:?}: {message}")]
    InvalidValue {
        field: String,
        value: String,
        message: String,
    },
}
