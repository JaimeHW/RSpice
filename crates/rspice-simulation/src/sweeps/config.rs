//! Sweep configuration, validation, and point labels.

use rspice_core::Value;
use rspice_model_library::CornerModelBinding;
use rspice_simulation_contract::config::FrequencySweep;
use rspice_vocabulary::product::ModelSections;

/// Explicit configuration for temperature sweep execution.
#[derive(Debug, Clone)]
pub struct TempRunConfig {
    pub temperatures_c: Vec<Value>,
    pub base_mode: CornerBaseMode,
}

impl Default for TempRunConfig {
    fn default() -> Self {
        Self {
            temperatures_c: vec![25.0],
            base_mode: CornerBaseMode::Op,
        }
    }
}

impl TempRunConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.temperatures_c.is_empty() {
            return Err("Temperature sweep requires at least one temperature point".to_string());
        }
        if self.temperatures_c.iter().any(|t| !t.is_finite()) {
            return Err("Temperature sweep points must be finite values".to_string());
        }
        validate_base_mode("Temperature sweep", &self.base_mode)
    }
}

/// Explicit configuration for corner sweep execution.
#[derive(Debug, Clone)]
pub struct CornerRunConfig {
    /// Every choice of model sections a point reads, each once: the test's
    /// own choice where no row sets a file's sections.
    pub section_sets: Vec<ModelSections>,
    pub voltages: Vec<Value>,
    /// Exact independent voltage-source instances forming the supply domain.
    /// Voltage corners never infer these from grounding or magnitude.
    pub supply_source_names: Vec<String>,
    pub temperatures_c: Vec<Value>,
    pub full_matrix: bool,
    pub nominal_voltage: Option<Value>,
    pub base_mode: CornerBaseMode,
    /// Explicit model sources keyed to the sections the points read. A point
    /// that names sections must be backed by a real library section; RSpice
    /// never fabricates a foundry corner by scaling model parameters
    /// heuristically.
    pub model_bindings: Vec<CornerModelBinding>,
    /// The exact points to run, when the declared space is not an axis
    /// composition.
    ///
    /// Empty means the axes compose as `full_matrix` says. Non-empty is the
    /// whole space: expansion returns this list unchanged, because a space that
    /// had points removed cannot be recovered from the axes that produced it.
    /// The axes still describe which values the points draw on, and the
    /// section sets still decide which model sections are materialized.
    pub points: Vec<CornerPoint>,
}

/// Base analysis executed at each corner point.
#[derive(Debug, Clone, Default)]
pub enum CornerBaseMode {
    /// Run DC operating point directly at each corner.
    #[default]
    Op,
    /// Preserve the selected operating-point card's startup and reporting controls.
    ConfiguredOp(Box<rspice_simulation_contract::config::OpConfig>),
    /// Run DC sweep and record the final converged point at each corner.
    DcSweep {
        modes: rspice_simulation_contract::config::DcSweepModes,
        source_name: String,
        start: Value,
        stop: Value,
        step: Value,
    },
    /// Run an authored two-source nested DC sweep at each point.
    DcSweepNested {
        modes: rspice_simulation_contract::config::DcSweepModes,
        source_name: String,
        start: Value,
        stop: Value,
        step: Value,
        /// The sources swept around the primary one, nearest it first.
        outer: Vec<rspice_simulation_contract::config::DcOuterSweep>,
    },
    /// Run transient analysis and record the terminal sample at each corner.
    Transient { stop_time: Value, step_time: Value },
    /// Run the complete authored transient window at each point.
    TransientWindow {
        stop_time: Value,
        step_time: Value,
        start_time: Value,
        max_timestep: Option<Value>,
        uic: bool,
    },
    /// Run AC analysis and record terminal-frequency magnitude at each corner.
    Ac {
        start_freq: Value,
        stop_freq: Value,
        points_per_unit: usize,
        sweep: FrequencySweep,
    },
}

impl CornerBaseMode {
    pub fn metric_label(&self) -> CornerMetricLabel {
        match self {
            Self::Ac { .. } => CornerMetricLabel::AcMagnitude,
            _ => CornerMetricLabel::Voltage,
        }
    }
}

impl Default for CornerRunConfig {
    fn default() -> Self {
        Self {
            section_sets: vec![ModelSections::chosen()],
            voltages: vec![1.0],
            supply_source_names: Vec::new(),
            temperatures_c: vec![25.0],
            full_matrix: true,
            nominal_voltage: Some(1.0),
            base_mode: CornerBaseMode::default(),
            model_bindings: Vec::new(),
            points: Vec::new(),
        }
    }
}

impl CornerRunConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.section_sets.is_empty() {
            return Err(
                "Corner analysis requires at least one choice of model sections".to_string(),
            );
        }
        if self.voltages.is_empty() {
            return Err("Corner analysis requires at least one voltage corner".to_string());
        }
        if self.voltages.iter().any(|v| !v.is_finite() || *v <= 0.0) {
            return Err(
                "Corner analysis voltage corners must be positive finite values".to_string(),
            );
        }
        let mut distinct_supply_values: Vec<u64> = if self.points.is_empty() {
            self.voltages.iter().map(|value| value.to_bits()).collect()
        } else {
            self.points
                .iter()
                .map(|point| point.voltage.to_bits())
                .collect()
        };
        distinct_supply_values.sort_unstable();
        distinct_supply_values.dedup();
        if distinct_supply_values.len() > 1 && self.supply_source_names.is_empty() {
            return Err(
                "Corner voltage sweeping requires explicitly bound supply-source instances"
                    .to_owned(),
            );
        }
        let mut seen_supply_sources = std::collections::BTreeSet::new();
        for source in &self.supply_source_names {
            if source.trim().is_empty()
                || source != source.trim()
                || source.chars().any(char::is_control)
                || !seen_supply_sources.insert(source.to_ascii_lowercase())
            {
                return Err(format!(
                    "Corner supply source binding {source:?} is empty, malformed, or duplicated"
                ));
            }
        }
        if self.temperatures_c.is_empty() {
            return Err("Corner analysis requires at least one temperature corner".to_string());
        }
        if self.temperatures_c.iter().any(|t| !t.is_finite()) {
            return Err("Corner analysis temperature corners must be finite values".to_string());
        }
        if let Some(vnom) = self.nominal_voltage
            && (!vnom.is_finite() || vnom <= 0.0)
        {
            return Err(
                "Corner analysis nominal voltage must be a positive finite value".to_string(),
            );
        }
        for point in &self.points {
            if !point.voltage.is_finite() || point.voltage <= 0.0 {
                return Err(
                    "Explicit corner points must carry positive finite voltages".to_string()
                );
            }
            if !point.temperature_c.is_finite() {
                return Err("Explicit corner points must carry finite temperatures".to_string());
            }
            // Model sections are materialized per section set, so a point
            // reading sections no set holds would be solved against whichever
            // sections were already loaded.
            if !self.section_sets.contains(&point.sections) {
                return Err(format!(
                    "An explicit corner point reads the sections {} which no section set declares",
                    point.sections.words()
                ));
            }
        }
        // An explicit list is already paired: it states each point in full, so
        // there are no axes left to align and nothing that could be cycled.
        if !self.full_matrix && self.points.is_empty() {
            // A diagonal sweep pairs the axes index by index. Axes of
            // different non-scalar lengths have no such pairing: continuing
            // would silently cycle the shorter one, producing a point set the
            // declaration never asked for and a manifest that could not
            // justify its own labels. A single-valued axis is shared by every
            // point, which is a pairing and is allowed.
            let mut lengths: Vec<usize> = [
                self.section_sets.len(),
                self.voltages.len(),
                self.temperatures_c.len(),
            ]
            .into_iter()
            .filter(|length| *length != 1)
            .collect();
            lengths.sort_unstable();
            lengths.dedup();
            if lengths.len() > 1 {
                return Err(format!(
                    "Diagonal corner sweeps require equal non-scalar axis lengths; this \
                     configuration declares {}. Implicit cycling is not performed.",
                    lengths
                        .iter()
                        .map(usize::to_string)
                        .collect::<Vec<_>>()
                        .join(" and ")
                ));
            }
        }
        for binding in &self.model_bindings {
            binding.validate()?;
        }
        // Every section set that is actually solved needs real library
        // sections. With an explicit list that is the list's own sets: a set
        // the axes declare but no point uses is never materialized, and
        // demanding sections for it would refuse a corner that does not run.
        if self.points.is_empty() {
            for sections in &self.section_sets {
                require_model_section(sections, &self.model_bindings)?;
            }
        } else {
            for point in &self.points {
                require_model_section(&point.sections, &self.model_bindings)?;
            }
        }
        validate_base_mode("Corner", &self.base_mode)?;
        Ok(())
    }
}

/// Refuse sections a point names that no real library section backs.
///
/// RSpice never fabricates a foundry corner by scaling model parameters, so
/// sections the deck cannot resolve are a corner that cannot be run at all.
fn require_model_section(
    sections: &ModelSections,
    bindings: &[CornerModelBinding],
) -> Result<(), String> {
    if sections.is_chosen()
        || bindings
            .iter()
            .any(|binding| binding.sections == *sections && binding.section.is_some())
    {
        return Ok(());
    }
    Err(format!(
        "The sections {} are read from no model file",
        sections.words()
    ))
}

pub fn validate_base_mode(context: &str, base_mode: &CornerBaseMode) -> Result<(), String> {
    match base_mode {
        CornerBaseMode::Op => {}
        CornerBaseMode::ConfiguredOp(config) => config.validate_for_execution()?,
        CornerBaseMode::DcSweep {
            source_name,
            start,
            stop,
            step,
            modes,
        } => {
            if source_name.trim().is_empty() {
                return Err(format!("{context} DC sweep requires a source name"));
            }
            modes
                .primary
                .validate(*start, *stop, *step)
                .map_err(|error| format!("{context}: {error}"))?;
        }
        CornerBaseMode::DcSweepNested {
            modes,
            source_name,
            start,
            stop,
            step,
            outer,
        } => {
            if source_name.trim().is_empty()
                || outer.is_empty()
                || outer.iter().any(|axis| axis.source.trim().is_empty())
            {
                return Err(format!(
                    "{context} nested DC sweep requires a name for every source"
                ));
            }
            modes.primary.validate(*start, *stop, *step)?;
            for (index, axis) in outer.iter().enumerate() {
                axis.validate()?;
                let inner = std::iter::once(source_name.as_str())
                    .chain(outer[..index].iter().map(|inner| inner.source.as_str()));
                if inner
                    .into_iter()
                    .any(|name| name.eq_ignore_ascii_case(&axis.source))
                {
                    return Err(format!(
                        "{context} nested DC base mode requires distinct sources"
                    ));
                }
            }
        }
        CornerBaseMode::Transient {
            stop_time,
            step_time,
        } => {
            validate_transient_base(context, *stop_time, *step_time, None, None)?;
        }
        CornerBaseMode::TransientWindow {
            stop_time,
            step_time,
            start_time,
            max_timestep,
            ..
        } => {
            validate_transient_base(
                context,
                *stop_time,
                *step_time,
                Some(*start_time),
                *max_timestep,
            )?;
        }
        CornerBaseMode::Ac {
            start_freq,
            stop_freq,
            points_per_unit,
            ..
        } => {
            if !start_freq.is_finite() || !stop_freq.is_finite() {
                return Err(format!(
                    "{} AC base mode requires finite start/stop frequencies",
                    context
                ));
            }
            if *start_freq <= 0.0 || *stop_freq <= 0.0 {
                return Err(format!(
                    "{} AC base mode frequencies must be positive values",
                    context
                ));
            }
            if stop_freq < start_freq {
                return Err(format!(
                    "{} AC base mode stop frequency must be >= start frequency",
                    context
                ));
            }
            if *points_per_unit == 0 {
                return Err(format!(
                    "{} AC base mode points_per_unit must be greater than zero",
                    context
                ));
            }
        }
    }
    Ok(())
}

fn validate_transient_base(
    context: &str,
    stop_time: Value,
    step_time: Value,
    start_time: Option<Value>,
    max_timestep: Option<Value>,
) -> Result<(), String> {
    rspice_core::execution::resolve_transient_maximum_step(
        step_time,
        stop_time,
        start_time,
        max_timestep,
    )
    .map(|_| ())
    .map_err(|error| format!("{context} transient base mode: {error}"))
}

/// One executable corner point.
///
/// Public because a filtered run space is delivered to the executor as its
/// points rather than as axes; the type is a plain triple of model sections,
/// supply and temperature and exposes no execution machinery.
#[derive(Debug, Clone, PartialEq)]
pub struct CornerPoint {
    /// The sections the point reads in place of the test's own choice.
    pub sections: ModelSections,
    pub voltage: Value,
    pub temperature_c: Value,
}

impl CornerPoint {
    pub fn label(&self) -> String {
        let supply_and_temperature = format!("{:.6}V_{:.6}C", self.voltage, self.temperature_c);
        if self.sections.is_chosen() {
            supply_and_temperature
        } else {
            format!("{}_{supply_and_temperature}", self.sections.words())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CornerMetricLabel {
    Voltage,
    AcMagnitude,
}

impl CornerMetricLabel {
    pub fn format_trace_name(self, node_name: &str) -> String {
        match self {
            Self::Voltage => format!("V({})", node_name),
            Self::AcMagnitude => format!("|V({})|", node_name),
        }
    }
}

impl CornerBaseMode {
    pub fn from_dc_config(config: &rspice_simulation_contract::config::DcSweepConfig) -> Self {
        if !config.outer.is_empty() {
            Self::DcSweepNested {
                source_name: config.source.clone(),
                start: config.start,
                stop: config.stop,
                step: config.step,
                outer: config.outer.clone(),
                modes: config.modes.clone(),
            }
        } else {
            let mut modes = config.modes.clone();
            if config.hysteresis {
                modes.primary = rspice_simulation_contract::config::DcAxisMode::List {
                    values: config.retrace_points(),
                };
            }
            Self::DcSweep {
                source_name: config.source.clone(),
                start: config.start,
                stop: config.stop,
                step: config.step,
                modes,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slow() -> ModelSections {
        ModelSections::chosen().with("models", &["ss".to_owned()])
    }

    #[test]
    fn named_sections_require_a_real_model_section() {
        let config = CornerRunConfig {
            section_sets: vec![slow()],
            ..CornerRunConfig::default()
        };

        let error = config
            .validate()
            .expect_err("synthetic process scaling must not be accepted");

        assert!(error.contains("read from no model file"), "{error}");
    }

    #[test]
    fn explicit_points_still_require_a_real_model_section_for_every_set_they_run() {
        let config = CornerRunConfig {
            section_sets: vec![ModelSections::chosen(), slow()],
            voltages: vec![1.0],
            temperatures_c: vec![25.0],
            points: vec![
                CornerPoint {
                    sections: ModelSections::chosen(),
                    voltage: 1.0,
                    temperature_c: 25.0,
                },
                CornerPoint {
                    sections: slow(),
                    voltage: 1.0,
                    temperature_c: 25.0,
                },
            ],
            ..CornerRunConfig::default()
        };

        let error = config
            .validate()
            .expect_err("an explicit list is not a way around the PDK binding rule");

        assert!(
            error.contains("The sections ss are read from no model file"),
            "{error}"
        );
    }

    #[test]
    fn a_section_set_no_explicit_point_runs_needs_no_binding() {
        let config = CornerRunConfig {
            section_sets: vec![ModelSections::chosen(), slow()],
            voltages: vec![1.0],
            temperatures_c: vec![25.0],
            points: vec![CornerPoint {
                sections: ModelSections::chosen(),
                voltage: 1.0,
                temperature_c: 25.0,
            }],
            ..CornerRunConfig::default()
        };

        config
            .validate()
            .expect("a declared-but-unreached corner binds nothing");
    }

    #[test]
    fn an_explicit_point_reading_undeclared_sections_is_refused() {
        let config = CornerRunConfig {
            section_sets: vec![ModelSections::chosen()],
            voltages: vec![1.0],
            temperatures_c: vec![25.0],
            points: vec![CornerPoint {
                sections: slow(),
                voltage: 1.0,
                temperature_c: 25.0,
            }],
            ..CornerRunConfig::default()
        };

        let error = config.validate().expect_err(
            "a point outside the section sets would be solved against the wrong models",
        );

        assert!(error.contains("which no section set declares"), "{error}");
    }

    #[test]
    fn an_explicit_list_is_exempt_from_the_diagonal_pairing_rule() {
        let config = CornerRunConfig {
            section_sets: vec![ModelSections::chosen()],
            voltages: vec![0.9, 1.0, 1.1],
            temperatures_c: vec![-40.0, 125.0],
            full_matrix: false,
            points: vec![CornerPoint {
                sections: ModelSections::chosen(),
                voltage: 0.9,
                temperature_c: 125.0,
            }],
            ..CornerRunConfig::default()
        };

        config
            .validate()
            .expect("an explicit list states each point in full, so there is nothing to pair");
    }
}
