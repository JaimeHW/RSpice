//! Simulation configuration resolution with explicit precedence.
//!
//! This module centralizes config layering for frontends:
//! 1. `base` configuration (frontend defaults / profile)
//! 2. netlist `.OPTIONS`
//! 3. explicit runtime overrides (CLI/UI/Python/etc.)

use super::{ConvergenceConfig, JfetLevel2Model, SimulationConfig, SpiceDialect};
use crate::Value;
use crate::netlist::SimulationOptions as NetlistSimulationOptions;
use crate::numerics::integration::{
    IntegrationMethod, TransientErrorControl, TransientLteReference, parse_integration_method,
};

/// Convergence preset selection used by frontends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConvergencePreset {
    Fast,
    Default,
    Robust,
}

impl ConvergencePreset {
    /// Parse convergence mode text (case-insensitive).
    pub fn from_mode_name(mode: &str) -> Option<Self> {
        if mode.eq_ignore_ascii_case("fast") {
            Some(Self::Fast)
        } else if mode.eq_ignore_ascii_case("robust") {
            Some(Self::Robust)
        } else if mode.eq_ignore_ascii_case("default") {
            Some(Self::Default)
        } else {
            None
        }
    }

    /// Build the preset convergence config.
    pub fn to_convergence_config(self) -> ConvergenceConfig {
        match self {
            Self::Fast => ConvergenceConfig::fast(),
            Self::Default => ConvergenceConfig::default(),
            Self::Robust => ConvergenceConfig::robust(),
        }
    }
}

/// Optional explicit overrides to apply after netlist options.
#[derive(Debug, Clone, Default)]
pub struct SimulationConfigOverrides {
    pub hdl_delay_select: Option<crate::config::HdlDelaySelect>,
    pub hdl_path_delays: Option<bool>,
    pub hdl_timing_checks: Option<bool>,
    pub temperature_kelvin: Option<Value>,
    pub max_iterations: Option<usize>,
    pub min_timestep: Option<Value>,
    pub max_timestep: Option<Value>,
    pub integration_method: Option<IntegrationMethod>,
    pub transient_trtol: Option<Value>,
    pub transient_event_flux_abstol: Option<Value>,
    pub transient_lte_reltol: Option<Value>,
    pub transient_lte_abstol: Option<Value>,
    pub transient_timeint_max_timestep: Option<Value>,
    pub transient_use_device_max_timestep: Option<bool>,
    pub transient_error_control: Option<TransientErrorControl>,
    pub transient_min_steps_between_breakpoints: Option<usize>,
    pub transient_timeint_nlmin: Option<usize>,
    pub transient_timeint_nlmax: Option<usize>,
    pub transient_timeint_min_order: Option<u8>,
    pub transient_timeint_max_order: Option<u8>,
    pub transient_timesteps_reversal: Option<bool>,
    pub transient_nonlinear_reltol: Option<Value>,
    pub transient_nonlinear_abstol: Option<Value>,
    pub transient_nonlinear_deltaxtol: Option<Value>,
    pub transient_nonlinear_rhstol: Option<Value>,
    pub transient_nonlinear_max_iterations: Option<usize>,
    pub transient_enforce_device_convergence: Option<bool>,
    pub transient_nonlinear_nox: Option<bool>,
    pub transient_lte_reference: Option<TransientLteReference>,
    pub transient_new_bp_stepping: Option<bool>,
    pub ramptime: Option<Value>,
    pub digital_delay_type: Option<i64>,
    pub convergence_preset: Option<ConvergencePreset>,
    /// Relative fallback for voltage, residual and transient controls.
    /// Explicit analysis-specific settings retain priority.
    pub reltol: Option<Value>,
    /// Branch-current absolute tolerance in amperes (SPICE ABSTOL).
    pub abstol: Option<Value>,
    pub voltage_abstol: Option<Value>,
    pub current_abstol: Option<Value>,
    pub charge_abstol: Option<Value>,
    pub residual_reltol: Option<Value>,
    pub gmin_initial: Option<Value>,
    pub device_voltage_limiting: Option<bool>,
    pub spice_dialect: Option<SpiceDialect>,
    pub jfet_level2_model: Option<JfetLevel2Model>,
}

/// Resolve the final simulation config from layered sources.
///
/// Precedence: `base` < `netlist_options` < `overrides`.
pub fn resolve_simulation_config(
    base: &SimulationConfig,
    netlist_options: Option<&NetlistSimulationOptions>,
    overrides: &SimulationConfigOverrides,
) -> SimulationConfig {
    let mut resolved = base.clone();

    let mut temperature = base.temperature;
    let mut max_iterations = base.max_iterations;
    let mut transient_max_iterations = base.transient_max_iterations;
    let mut min_timestep = base.min_timestep;
    let mut max_timestep = base.max_timestep;
    let mut integration_method = base.integration_method;
    let mut transient_trtol = base.transient_trtol;
    let mut transient_lte_reltol = base.transient_lte_reltol;
    let mut transient_lte_abstol = base.transient_lte_abstol;
    let mut transient_timeint_max_timestep = base.transient_timeint_max_timestep;
    let mut transient_use_device_max_timestep = base.transient_use_device_max_timestep;
    let mut transient_error_control = base.transient_error_control;
    let mut transient_min_steps_between_breakpoints = base.transient_min_steps_between_breakpoints;
    let mut transient_timeint_nlmin = base.transient_timeint_nlmin;
    let mut transient_timeint_nlmax = base.transient_timeint_nlmax;
    let mut transient_timeint_min_order = base.transient_timeint_min_order;
    let mut transient_timeint_max_order = base.transient_timeint_max_order;
    let mut transient_timesteps_reversal = base.transient_timesteps_reversal;
    let mut transient_nonlinear_reltol = base.transient_nonlinear_reltol;
    let mut transient_nonlinear_abstol = base.transient_nonlinear_abstol;
    let mut transient_nonlinear_deltaxtol = base.transient_nonlinear_deltaxtol;
    let mut transient_nonlinear_rhstol = base.transient_nonlinear_rhstol;
    let mut transient_nonlinear_max_iterations = base.transient_nonlinear_max_iterations;
    let mut transient_enforce_device_convergence = base.transient_enforce_device_convergence;
    let mut transient_nonlinear_nox = base.transient_nonlinear_nox;
    let mut transient_nonlinear_near_convergence = base.transient_nonlinear_near_convergence;
    let mut transient_nonlinear_small_update = base.transient_nonlinear_small_update;
    // The default depends on the selected controller after all TIMEINT
    // options and caller overrides have been resolved.
    let mut transient_lte_reference = base.transient_lte_reference;
    let mut transient_new_bp_stepping = base.transient_new_bp_stepping;
    let mut ramptime = base.ramptime;
    let mut digital_delay_type = base.digital_delay_type;
    let mut voltage_reltol = base.convergence_config.voltage_reltol;
    let mut voltage_abstol = base.convergence_config.voltage_abstol;
    let mut current_abstol = base.convergence_config.current_abstol;
    let mut charge_abstol = base.convergence_config.charge_abstol;
    let mut residual_reltol = base.convergence_config.residual_reltol;
    let mut gmin_initial = base.convergence_config.gmin_initial;
    let gmin_target = base.convergence_config.gmin_target;
    let mut junction_gmin_target = base.convergence_config.junction_gmin_target;
    let mut b3soi_gmin_scaling = base.b3soi_gmin_scaling;
    let mut device_voltage_limiting = base.device_voltage_limiting;
    let mut nonlinear_continuation = base.convergence_config.nonlinear_continuation;

    if let Some(opts) = netlist_options {
        if let Some(pivrel) = opts.pivrel {
            resolved.matrix_pivot_tolerance = pivrel;
        }
        if let Some(pivtol) = opts.pivtol {
            resolved.matrix_absolute_pivot_tolerance = pivtol;
        }
        if let Some(mode) = opts.nonlinear_continuation {
            nonlinear_continuation = Some(mode);
        }
        // A natural-parameter continuation on `GSTEPPING` is the nodal GMIN
        // homotopy Xyce's `CONTINUATION=GMIN` runs: N_NLS_NOX_Interface.C
        // hands that parameter to the solver's GMIN augmentation, not to a
        // device.
        if nonlinear_continuation == Some(crate::config::NonlinearContinuationMode::Natural)
            && !opts.loca_continuation_parameters.is_empty()
            && opts
                .loca_continuation_parameters
                .iter()
                .all(|name| name.eq_ignore_ascii_case("GSTEPPING"))
        {
            nonlinear_continuation = Some(crate::config::NonlinearContinuationMode::Gmin);
        }
        // The continuation rungs and the damping strategy are written onto
        // `resolved` here rather than held in a local: they are exactly the
        // five fields a `convergence_preset` override is made of, and a local
        // written back at the end of this function would replay the base
        // config over the preset and make that override inert.
        if let Some(enabled) = opts.gmin_stepping {
            resolved.convergence_config.gmin_stepping = enabled;
        }
        if let Some(enabled) = opts.source_stepping {
            resolved.convergence_config.source_stepping = enabled;
        }
        if let Some(enabled) = opts.pseudo_transient {
            resolved.convergence_config.pseudo_transient = enabled;
        }
        if let Some(enabled) = opts.arc_length {
            resolved.convergence_config.arc_length = enabled;
        }
        if let Some(strategy) = opts.damping_strategy {
            resolved.convergence_config.damping_strategy = strategy;
        }
        if let Some(backend) = opts.matrix_solver {
            resolved.matrix_solver = Some(backend);
        }
        if let Some(floor) = opts.timeint_min_timestep {
            min_timestep = floor;
        }
        // `MAXTIMESTEP` and `TIMEINT DELMAX` resolve to two different fields
        // on purpose: the transient engine applies both as separate clamps,
        // so a deck that states one must leave the other exactly as it found
        // it or the tighter bound would be silently replaced by the looser.
        if let Some(ceiling) = opts.max_timestep {
            max_timestep = ceiling;
        }
        if let Some(temp_celsius) = opts.temp {
            temperature = temp_celsius + 273.15;
        }
        if let Some(itl1) = opts.itl1 {
            max_iterations = itl1;
        }
        if let Some(itl2) = opts.itl2 {
            resolved.dc_transfer_max_iterations = itl2;
        }
        if let Some(itl4) = opts.itl4 {
            transient_max_iterations = itl4;
        }
        if let Some(method) = opts.method.as_deref().and_then(parse_integration_method) {
            integration_method = method;
        }
        if let Some(trtol) = opts.trtol {
            transient_trtol = Some(trtol);
        }
        // Every default is above 1 where TRTOL applies.
        if let Some(trtol) = opts.xtrtol
            && transient_trtol.is_none_or(|stated| stated > 1.0)
        {
            transient_trtol = Some(trtol);
        }
        if let Some(absolute) = opts.eventfluxtol {
            resolved.transient_event_flux_abstol = absolute;
        }
        if let Some(reltol) = opts.timeint_reltol {
            transient_lte_reltol = Some(reltol);
        }
        if let Some(abstol) = opts.timeint_abstol {
            transient_lte_abstol = Some(abstol);
        }
        if let Some(delmax) = opts.timeint_delmax {
            transient_timeint_max_timestep = Some(delmax);
        }
        if let Some(enabled) = opts.timeint_use_device_max_timestep {
            transient_use_device_max_timestep = Some(enabled);
        }
        if let Some(control) = opts.timeint_error_control {
            transient_error_control = control;
        }
        if let Some(steps) = opts.timeint_min_steps_between_breakpoints {
            transient_min_steps_between_breakpoints = Some(steps);
        }
        if let Some(nlmin) = opts.timeint_nlmin {
            transient_timeint_nlmin = nlmin;
        }
        if let Some(nlmax) = opts.timeint_nlmax {
            transient_timeint_nlmax = nlmax;
        }
        if let Some(order) = opts.timeint_min_order {
            transient_timeint_min_order = order;
        }
        if let Some(order) = opts.timeint_max_order {
            transient_timeint_max_order = order;
        }
        if let Some(enabled) = opts.timeint_timesteps_reversal {
            transient_timesteps_reversal = enabled;
        }
        if let Some(reltol) = opts.nonlin_transient_reltol {
            transient_nonlinear_reltol = Some(reltol);
        }
        if let Some(abstol) = opts.nonlin_transient_abstol {
            transient_nonlinear_abstol = Some(abstol);
        }
        if let Some(deltaxtol) = opts.nonlin_transient_deltaxtol {
            transient_nonlinear_deltaxtol = Some(deltaxtol);
        }
        if let Some(rhstol) = opts.nonlin_transient_rhstol {
            transient_nonlinear_rhstol = Some(rhstol);
        }
        if let Some(maxstep) = opts.nonlin_transient_maxstep {
            transient_nonlinear_max_iterations = Some(maxstep);
        }
        if let Some(enforce) = opts.nonlin_transient_enforce_device_convergence {
            transient_enforce_device_convergence = Some(enforce);
        }
        if let Some(nox) = opts.nonlin_transient_nox {
            transient_nonlinear_nox = Some(nox);
        }
        if let Some(accept) = opts.timeint_nl_near_convergence {
            transient_nonlinear_near_convergence = Some(accept);
        }
        if let Some(accept) = opts.timeint_nl_small_update {
            transient_nonlinear_small_update = Some(accept);
        }
        if let Some(reference) = opts.transient_lte_reference {
            transient_lte_reference = Some(reference);
        }
        if let Some(enabled) = opts.transient_new_bp_stepping {
            transient_new_bp_stepping = enabled;
        }
        if let Some(value) = opts.ramptime {
            ramptime = value;
        }
        if let Some(value) = opts.digital_delay_type {
            digital_delay_type = Some(value);
        }
        if let Some(reltol) = opts.reltol {
            // The legacy `tolerance` field supplies an absolute voltage
            // fallback. A relative option must not change that fallback.
            voltage_reltol = reltol;
            if opts.residual_reltol.is_none() {
                residual_reltol = reltol;
            }
        }
        if let Some(vntol) = opts.vntol {
            voltage_abstol = vntol;
        }
        if let Some(iabstol) = opts.iabstol.or(opts.abstol) {
            current_abstol = iabstol;
        }
        if let Some(chgtol) = opts.chgtol {
            charge_abstol = chgtol;
        }
        if let Some(residual) = opts.residual_reltol {
            residual_reltol = residual;
        }
        if let Some(gmin) = opts.gmin {
            junction_gmin_target = gmin;
            if gmin_initial < gmin {
                gmin_initial = gmin;
            }
        }
        if let Some(scaling) = opts.b3soi_gmin_scaling {
            b3soi_gmin_scaling = scaling;
        }
        if let Some(enabled) = opts.device_voltage_limiting {
            device_voltage_limiting = enabled;
        }
        if let Some(rshunt) = opts.rshunt {
            resolved.rshunt = Some(rshunt);
        }
        if let Some(cshunt) = opts.cshunt {
            resolved.cshunt = Some(cshunt);
        }
        // Written straight onto `resolved` rather than through a local: the
        // bypass bounds have no second source to reconcile against, and a
        // stated bound applies whether or not the same card also turns bypass
        // on, so a later `.OPTIONS BYPASS` picks it up.
        if let Some(bypass) = opts.bypass {
            resolved.bypass_config.enabled = bypass;
        }
        if let Some(reltol) = opts.bypass_reltol {
            resolved.bypass_config.reltol = reltol;
        }
        if let Some(abstol) = opts.bypass_abstol {
            resolved.bypass_config.abstol = abstol;
        }
    }

    if let Some(temp_k) = overrides.temperature_kelvin {
        temperature = temp_k;
    }
    if let Some(iters) = overrides.max_iterations {
        max_iterations = iters;
        transient_max_iterations = iters;
        transient_nonlinear_max_iterations = Some(iters);
    }
    if let Some(min_step) = overrides.min_timestep {
        min_timestep = min_step;
    }
    if let Some(max_step) = overrides.max_timestep {
        max_timestep = max_step;
    }
    if let Some(method) = overrides.integration_method {
        integration_method = method;
    }
    if overrides.transient_trtol.is_some() {
        transient_trtol = overrides.transient_trtol;
    }
    if let Some(absolute) = overrides.transient_event_flux_abstol {
        resolved.transient_event_flux_abstol = absolute;
    }
    if let Some(reltol) = overrides.transient_lte_reltol {
        transient_lte_reltol = Some(reltol);
    }
    if let Some(abstol) = overrides.transient_lte_abstol {
        transient_lte_abstol = Some(abstol);
    }
    if let Some(delmax) = overrides.transient_timeint_max_timestep {
        transient_timeint_max_timestep = Some(delmax);
    }
    if let Some(enabled) = overrides.transient_use_device_max_timestep {
        transient_use_device_max_timestep = Some(enabled);
    }
    if let Some(reltol) = overrides.transient_nonlinear_reltol {
        transient_nonlinear_reltol = Some(reltol);
    }
    if let Some(abstol) = overrides.transient_nonlinear_abstol {
        transient_nonlinear_abstol = Some(abstol);
    }
    if let Some(deltaxtol) = overrides.transient_nonlinear_deltaxtol {
        transient_nonlinear_deltaxtol = Some(deltaxtol);
    }
    if let Some(rhstol) = overrides.transient_nonlinear_rhstol {
        transient_nonlinear_rhstol = Some(rhstol);
    }
    if let Some(maxstep) = overrides.transient_nonlinear_max_iterations {
        transient_nonlinear_max_iterations = Some(maxstep);
    }
    if let Some(enforce) = overrides.transient_enforce_device_convergence {
        transient_enforce_device_convergence = Some(enforce);
    }
    if let Some(nox) = overrides.transient_nonlinear_nox {
        transient_nonlinear_nox = Some(nox);
    }
    if let Some(value) = overrides.ramptime {
        ramptime = value;
    }
    if let Some(value) = overrides.digital_delay_type {
        digital_delay_type = Some(value);
    }
    if let Some(reltol) = overrides.reltol {
        voltage_reltol = reltol;
        if netlist_options.is_none_or(|opts| opts.residual_reltol.is_none()) {
            residual_reltol = reltol;
        }
    }
    if let Some(abstol) = overrides.abstol {
        current_abstol = abstol;
    }
    if let Some(vabstol) = overrides.voltage_abstol {
        voltage_abstol = vabstol;
    }
    if let Some(iabstol) = overrides.current_abstol {
        current_abstol = iabstol;
    }
    if let Some(chgtol) = overrides.charge_abstol {
        charge_abstol = chgtol;
    }
    if let Some(residual) = overrides.residual_reltol {
        residual_reltol = residual;
    }
    if let Some(gmin) = overrides.gmin_initial {
        gmin_initial = gmin;
    }
    if let Some(enabled) = overrides.device_voltage_limiting {
        device_voltage_limiting = enabled;
    }
    if let Some(dialect) = overrides
        .spice_dialect
        .or_else(|| netlist_options.and_then(|options| options.spice_dialect))
    {
        resolved = resolved.with_spice_dialect(dialect);
    }
    if let Some(model) = overrides.jfet_level2_model {
        resolved.jfet_level2_model = model;
    }
    if let Some(reference) = overrides.transient_lte_reference {
        transient_lte_reference = Some(reference);
    }
    if let Some(enabled) = overrides.transient_new_bp_stepping {
        transient_new_bp_stepping = enabled;
    }
    if let Some(control) = overrides.transient_error_control {
        transient_error_control = control;
    }
    if let Some(steps) = overrides.transient_min_steps_between_breakpoints {
        transient_min_steps_between_breakpoints = Some(steps);
    }
    if let Some(nlmin) = overrides.transient_timeint_nlmin {
        transient_timeint_nlmin = nlmin;
    }
    if let Some(nlmax) = overrides.transient_timeint_nlmax {
        transient_timeint_nlmax = nlmax;
    }
    if let Some(order) = overrides.transient_timeint_min_order {
        transient_timeint_min_order = order;
    }
    if let Some(order) = overrides.transient_timeint_max_order {
        transient_timeint_max_order = order;
    }
    if let Some(enabled) = overrides.transient_timesteps_reversal {
        transient_timesteps_reversal = enabled;
    }

    if let Some(preset) = overrides.convergence_preset {
        resolved.convergence_config = preset.to_convergence_config();
    }

    resolved.temperature = temperature;
    resolved.max_iterations = max_iterations;
    resolved.transient_max_iterations = transient_max_iterations;
    resolved.min_timestep = min_timestep;
    resolved.max_timestep = max_timestep;
    resolved.integration_method = integration_method;
    resolved.transient_trtol = transient_trtol;
    resolved.transient_lte_reltol = transient_lte_reltol;
    resolved.transient_lte_abstol = transient_lte_abstol;
    resolved.transient_timeint_max_timestep = transient_timeint_max_timestep;
    resolved.transient_use_device_max_timestep = transient_use_device_max_timestep;
    resolved.transient_error_control = transient_error_control;
    resolved.transient_min_steps_between_breakpoints = transient_min_steps_between_breakpoints;
    resolved.transient_timeint_nlmin = transient_timeint_nlmin;
    resolved.transient_timeint_nlmax = transient_timeint_nlmax;
    resolved.transient_timeint_min_order = transient_timeint_min_order;
    resolved.transient_timeint_max_order = transient_timeint_max_order;
    resolved.transient_timesteps_reversal = transient_timesteps_reversal;
    resolved.transient_nonlinear_reltol = transient_nonlinear_reltol;
    resolved.transient_nonlinear_abstol = transient_nonlinear_abstol;
    resolved.transient_nonlinear_deltaxtol = transient_nonlinear_deltaxtol;
    resolved.transient_nonlinear_rhstol = transient_nonlinear_rhstol;
    resolved.transient_nonlinear_max_iterations = transient_nonlinear_max_iterations;
    resolved.transient_enforce_device_convergence = transient_enforce_device_convergence;
    resolved.transient_nonlinear_nox = transient_nonlinear_nox;
    resolved.transient_nonlinear_near_convergence = transient_nonlinear_near_convergence;
    resolved.transient_nonlinear_small_update = transient_nonlinear_small_update;
    resolved.transient_new_bp_stepping = transient_new_bp_stepping;

    // General RELTOL is dimensionless. Supply it only where the caller or
    // deck did not select independent tolerances. Never treat an inherited
    // value as a request for Xyce's weighted Newton test on native solves:
    // those already inherit voltage_reltol. ABSTOL, VNTOL and CHGTOL have
    // different units and cannot fill a mixed-vector tolerance.
    if let Some(general) = overrides
        .reltol
        .or_else(|| netlist_options.and_then(|opts| opts.reltol))
    {
        resolved.transient_lte_reltol.get_or_insert(general);
        if resolved.resolved_transient_numerical_policy().nonlinear
            == crate::config::NonlinearPolicy::Xyce
        {
            resolved.transient_nonlinear_reltol.get_or_insert(general);
        }
    }
    resolved.transient_lte_reference = Some(transient_lte_reference.unwrap_or_else(|| {
        resolved
            .resolved_transient_numerical_policy()
            .timestep
            .default_lte_reference()
    }));
    resolved.ramptime = ramptime;
    resolved.digital_delay_type = digital_delay_type;
    resolved.convergence_config.voltage_reltol = voltage_reltol;
    resolved.convergence_config.voltage_abstol = voltage_abstol;
    resolved.convergence_config.current_abstol = current_abstol;
    resolved.convergence_config.charge_abstol = charge_abstol;
    resolved.convergence_config.residual_reltol = residual_reltol;
    resolved.convergence_config.gmin_initial = gmin_initial;
    resolved.convergence_config.gmin_target = gmin_target;
    resolved.convergence_config.junction_gmin_target = junction_gmin_target;
    resolved.convergence_config.nonlinear_continuation = nonlinear_continuation;
    resolved.b3soi_gmin_scaling = b3soi_gmin_scaling;
    resolved.device_voltage_limiting = device_voltage_limiting;
    if resolved.convergence_config.gmin_target > resolved.convergence_config.gmin_initial {
        resolved.convergence_config.gmin_initial = resolved.convergence_config.gmin_target;
    }
    if resolved.convergence_config.junction_gmin_target > resolved.convergence_config.gmin_initial {
        resolved.convergence_config.gmin_initial = resolved.convergence_config.junction_gmin_target;
    }
    if let Some(opts) = netlist_options {
        resolve_hdl_options(&mut resolved.hdl, opts);
    }
    // Presence is authoritative even for an explicit `typ` or `yes`.
    if let Some(selection) = overrides.hdl_delay_select {
        resolved.hdl.delay_select = selection;
    }
    if let Some(enabled) = overrides.hdl_path_delays {
        resolved.hdl.path_delays = enabled;
    }
    if let Some(enabled) = overrides.hdl_timing_checks {
        resolved.hdl.timing_checks = enabled;
    }

    resolved
}

/// The deck's HDL options under the front end's:
/// the deck's plusargs follow the command line's, so the first match is the
/// command line's, and a command-line run directory, delay selection or
/// path delays left out wins.
fn resolve_hdl_options(hdl: &mut crate::config::HdlRunConfig, options: &NetlistSimulationOptions) {
    if let Some(seed) = options.hdl_seed {
        hdl.seed = seed;
    }
    if let Some(plusargs) = &options.hdl_plusargs {
        hdl.plusargs.extend(plusargs.iter().cloned());
    }
    if hdl.run_directory.is_none()
        && let Some(directory) = &options.hdl_rundir
    {
        // A deck's relative run directory is relative to the deck, as its
        // other file references are; the command line's to the working
        // directory. Either slash separates its directories, as in an
        // `.include`.
        let directory = crate::netlist::source_path_literal_to_host_path(directory);
        hdl.run_directory = Some(match &hdl.deck_directory {
            Some(deck) if directory.is_relative() => deck.join(directory),
            _ => directory,
        });
    }
    if hdl.delay_select == crate::config::HdlDelaySelect::Typ
        && let Some(selection) = options.hdl_delay_select
    {
        hdl.delay_select = selection;
    }
    if hdl.path_delays
        && let Some(enabled) = options.hdl_path_delays
    {
        hdl.path_delays = enabled;
    }
    if hdl.timing_checks
        && let Some(enabled) = options.hdl_timing_checks
    {
        hdl.timing_checks = enabled;
    }
    if let Some(map) = &options.hdl_libmap {
        hdl.library_map = Some(crate::netlist::source_path_literal_to_host_path(map));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_voltage_limiting_follows_base_deck_override_precedence() {
        let base = SimulationConfig {
            device_voltage_limiting: true,
            ..Default::default()
        };
        let options = NetlistSimulationOptions {
            device_voltage_limiting: Some(false),
            ..Default::default()
        };
        let deck =
            resolve_simulation_config(&base, Some(&options), &SimulationConfigOverrides::default());
        assert!(!deck.device_voltage_limiting);

        let overridden = resolve_simulation_config(
            &base,
            Some(&options),
            &SimulationConfigOverrides {
                device_voltage_limiting: Some(true),
                ..Default::default()
            },
        );
        assert!(overridden.device_voltage_limiting);
        assert!(SimulationConfig::default().device_voltage_limiting);
    }

    #[test]
    fn relative_tolerance_changes_preserve_absolute_voltage_and_current_tolerances() {
        for absolute in [0.0, 2e-7] {
            let mut base = SimulationConfig {
                tolerance: 3e-6,
                ..Default::default()
            };
            base.convergence_config.voltage_abstol = absolute;
            let expected = crate::Engine::new(base.clone());
            let options = NetlistSimulationOptions {
                reltol: Some(1e-4),
                ..Default::default()
            };
            for override_relative in [None, Some(1e-5)] {
                let overrides = SimulationConfigOverrides {
                    reltol: override_relative,
                    ..Default::default()
                };
                let resolved = resolve_simulation_config(&base, Some(&options), &overrides);
                let engine = crate::Engine::new(resolved);
                assert_eq!(engine.voltage_reltol(), override_relative.unwrap_or(1e-4));
                assert_eq!(engine.voltage_abstol(), expected.voltage_abstol());
                assert_eq!(engine.current_abstol(), expected.current_abstol());
                assert_eq!(
                    engine.transient_lte_abstol(),
                    expected.transient_lte_abstol()
                );
            }
        }
    }

    #[test]
    fn deck_abstol_updates_current_tolerance_only() {
        let mut base = SimulationConfig::default();
        base.convergence_config.voltage_abstol = 1.0e-6;
        base.convergence_config.current_abstol = 1.0e-12;

        let options = NetlistSimulationOptions {
            abstol: Some(5.0e-9),
            ..Default::default()
        };

        let resolved =
            resolve_simulation_config(&base, Some(&options), &SimulationConfigOverrides::default());

        assert_eq!(resolved.convergence_config.voltage_abstol, 1.0e-6);
        assert_eq!(resolved.convergence_config.current_abstol, 5.0e-9);
    }

    #[test]
    fn deck_vntol_and_iabstol_remain_independent() {
        let base = SimulationConfig::default();
        let options = NetlistSimulationOptions {
            abstol: Some(5.0e-9),
            vntol: Some(2.0e-6),
            iabstol: Some(7.0e-12),
            ..Default::default()
        };

        let resolved =
            resolve_simulation_config(&base, Some(&options), &SimulationConfigOverrides::default());

        assert_eq!(resolved.convergence_config.voltage_abstol, 2.0e-6);
        assert_eq!(resolved.convergence_config.current_abstol, 7.0e-12);
    }

    #[test]
    fn deck_trtol_updates_transient_tolerance_factor() {
        let base = SimulationConfig {
            transient_trtol: Some(5.0),
            ..Default::default()
        };
        let options = NetlistSimulationOptions {
            trtol: Some(2.25),
            ..Default::default()
        };

        let resolved =
            resolve_simulation_config(&base, Some(&options), &SimulationConfigOverrides::default());

        assert_eq!(resolved.transient_trtol, Some(2.25));
    }

    #[test]
    fn event_flux_tolerance_resolves_precedence_and_rejects_invalid_values() {
        let base = SimulationConfig::default();
        assert_eq!(base.transient_event_flux_abstol, 1e-24);
        let deck = crate::Netlist::parse(
            "event flux options\nR1 1 0 1k\n.options eventfluxtol=2e-24\n.options eventfluxtol=3e-24\n.end\n",
        )
        .unwrap();
        let resolved = resolve_simulation_config(&base, Some(&deck.options), &Default::default());
        assert_eq!(resolved.transient_event_flux_abstol, 3e-24);
        let overrides = SimulationConfigOverrides {
            transient_event_flux_abstol: Some(4e-24),
            ..Default::default()
        };
        let resolved = resolve_simulation_config(&base, Some(&deck.options), &overrides);
        assert_eq!(resolved.transient_event_flux_abstol, 4e-24);
        resolved.validate().unwrap();
        let variables = deck.params.clone();
        let mut circuit = crate::engine::ControlCircuit::new(deck).unwrap();
        let engine = crate::Engine::try_new_with_resolved_config(resolved).unwrap();
        for (arguments, accepted) in [("eventfluxtol=5e-24", true), ("eventfluxtol=0", false)] {
            let result = circuit.execute(
                &engine,
                &crate::control_protocol::ControlCommand {
                    line: 7,
                    name: "option".into(),
                    arguments: arguments.into(),
                },
                &variables,
                &crate::abort_signal::NoAbort,
            );
            assert_eq!(result.is_ok(), accepted);
            assert_eq!(circuit.netlist().options.eventfluxtol, Some(5e-24));
        }
        for invalid in [0.0, -1.0, Value::NAN, Value::INFINITY] {
            let config = SimulationConfig {
                transient_event_flux_abstol: invalid,
                ..base.clone()
            };
            assert!(config.validate().is_err());
        }
        for invalid in ["0", "-1", "1e999"] {
            assert!(
                crate::Netlist::parse(&format!(
                    "invalid event flux\nR1 1 0 1k\n.options eventfluxtol={invalid}\n.end\n"
                ))
                .is_err()
            );
        }
    }

    #[test]
    fn numerical_policy_is_independent_of_dialect_and_preserves_explicit_controls() {
        use crate::config::NumericalPolicy;
        for dialect in [
            SpiceDialect::BestAvailable,
            SpiceDialect::Ngspice,
            SpiceDialect::Xyce,
        ] {
            let options = NetlistSimulationOptions {
                spice_dialect: Some(dialect),
                ..Default::default()
            };
            for (policy, reference, trtol) in [
                (
                    NumericalPolicy::NATIVE,
                    TransientLteReference::PredictorLocal,
                    2.0,
                ),
                (
                    NumericalPolicy::NGSPICE,
                    TransientLteReference::PredictorLocal,
                    7.0,
                ),
                (
                    NumericalPolicy::XYCE,
                    TransientLteReference::PointGlobal,
                    1.0,
                ),
            ] {
                let base = SimulationConfig::default().with_numerical_policy(policy);
                let resolved =
                    resolve_simulation_config(&base, Some(&options), &Default::default());
                assert_eq!(resolved.spice_dialect, dialect);
                assert_eq!(resolved.resolved_numerical_policy(), policy);
                assert_eq!(resolved.resolved_transient_lte_reference(), reference);
                assert_eq!(resolved.resolved_transient_trtol(), trtol);

                let overrides = SimulationConfigOverrides {
                    spice_dialect: Some(SpiceDialect::Xyce),
                    transient_lte_reference: Some(TransientLteReference::SignalLocal),
                    transient_lte_reltol: Some(7e-7),
                    ..Default::default()
                };
                let explicit = resolve_simulation_config(&base, Some(&options), &overrides);
                assert_eq!(explicit.resolved_numerical_policy(), policy);
                assert_eq!(
                    explicit.resolved_transient_lte_reference(),
                    TransientLteReference::SignalLocal
                );
                assert_eq!(explicit.transient_lte_reltol, Some(7e-7));
            }
        }
    }

    #[test]
    fn general_relative_tolerances_supply_only_missing_analysis_settings() {
        use crate::Engine;
        use crate::config::NumericalPolicy;
        let general = NetlistSimulationOptions {
            reltol: Some(2e-6),
            ..Default::default()
        };
        let caller = SimulationConfigOverrides {
            reltol: Some(3e-7),
            ..Default::default()
        };
        for policy in [
            NumericalPolicy::XYCE,
            NumericalPolicy::NGSPICE,
            NumericalPolicy::NATIVE,
        ] {
            let base = SimulationConfig::default().with_numerical_policy(policy);
            for (deck, overrides, expected) in [
                (None, &caller, 3e-7),
                (Some(&general), &caller, 3e-7),
                (Some(&general), &SimulationConfigOverrides::default(), 2e-6),
            ] {
                let config = resolve_simulation_config(&base, deck, overrides);
                assert_eq!(config.resolved_transient_numerical_policy(), policy);
                assert_eq!(config.convergence_config.residual_reltol, expected);
                let engine = Engine::new_with_resolved_config(config);
                assert_eq!(engine.transient_lte_reltol(), expected);
                assert_eq!(engine.transient_nonlinear_reltol(), expected);
            }

            let specific = NetlistSimulationOptions {
                reltol: Some(1e-5),
                residual_reltol: Some(2e-5),
                timeint_reltol: Some(3e-5),
                nonlin_transient_reltol: Some(4e-5),
                ..Default::default()
            };
            let config = resolve_simulation_config(&base, Some(&specific), &caller);
            assert_eq!(config.convergence_config.voltage_reltol, 3e-7);
            assert_eq!(config.convergence_config.residual_reltol, 2e-5);
            assert_eq!(config.transient_lte_reltol, Some(3e-5));
            assert_eq!(config.transient_nonlinear_reltol, Some(4e-5));
        }
    }

    #[test]
    fn current_absolute_override_does_not_replace_voltage_charge_or_weighted_limits() {
        let options = NetlistSimulationOptions {
            vntol: Some(1.2e-6),
            chgtol: Some(3e-14),
            timeint_abstol: Some(4e-7),
            nonlin_transient_abstol: Some(5e-7),
            ..Default::default()
        };
        let overrides = SimulationConfigOverrides {
            abstol: Some(6e-13),
            ..Default::default()
        };
        let config =
            resolve_simulation_config(&SimulationConfig::default(), Some(&options), &overrides);
        assert_eq!(config.convergence_config.current_abstol, 6e-13);
        assert_eq!(config.convergence_config.voltage_abstol, 1.2e-6);
        assert_eq!(config.convergence_config.charge_abstol, 3e-14);
        assert_eq!(config.transient_lte_abstol, Some(4e-7));
        assert_eq!(config.transient_nonlinear_abstol, Some(5e-7));
    }

    #[test]
    fn numerical_policy_honors_controller_specific_options_on_independent_axes() {
        use crate::config::{NonlinearPolicy, NumericalPolicy, TimestepPolicy};

        let base = SimulationConfig::default().with_numerical_policy(NumericalPolicy::NATIVE);
        let resolve = |source: &str| {
            let deck =
                crate::Netlist::parse(&format!("controls\nR1 in 0 1k\n{source}\n.end\n")).unwrap();
            resolve_simulation_config(&base, Some(&deck.options), &Default::default())
        };
        let time = resolve(".options TIMEINT ERROPTION=1");
        assert_eq!(
            time.resolved_transient_numerical_policy(),
            NumericalPolicy {
                timestep: TimestepPolicy::Xyce,
                ..NumericalPolicy::NATIVE
            }
        );
        assert_eq!(
            time.effective_transient_min_steps_between_breakpoints(),
            Some(10)
        );
        assert_eq!(
            time.resolved_transient_lte_reference(),
            TransientLteReference::PointGlobal
        );
        let disabled = resolve(".options TIMEINT ERROPTION=1 MINTIMESTEPSBP=0");
        assert_eq!(
            disabled.effective_transient_min_steps_between_breakpoints(),
            None
        );
        let control = resolve(".options NONLIN-TRAN NOX=1 RHSTOL=1e-8");
        assert_eq!(
            control.resolved_transient_numerical_policy(),
            NumericalPolicy {
                nonlinear: NonlinearPolicy::Xyce,
                ..NumericalPolicy::NATIVE
            }
        );
        assert_eq!(control.transient_nonlinear_rhstol, Some(1e-8));
        let both = resolve(".options TIMEINT MAXORD=1\n.options NONLIN-TRAN DELTAXTOL=0.2");
        assert_eq!(
            both.resolved_transient_numerical_policy(),
            NumericalPolicy {
                timestep: TimestepPolicy::Xyce,
                nonlinear: NonlinearPolicy::Xyce,
                ..NumericalPolicy::NATIVE
            }
        );
        assert_eq!(both.numerical_policy, Some(NumericalPolicy::NATIVE));
        assert_eq!(both.resolved_numerical_policy(), NumericalPolicy::NATIVE);
        let shared = resolve(
            ".options TIMEINT RELTOL=1e-8 ABSTOL=2e-9 DELMAX=3e-6\n.options TRTOL=4\n.options NONLIN-TRAN MAXSTEP=7",
        );
        assert_eq!(
            shared.resolved_transient_numerical_policy(),
            NumericalPolicy::NATIVE
        );
        assert_eq!(shared.resolved_transient_trtol(), 4.0);
        assert_eq!(shared.transient_lte_reltol, Some(1e-8));
        assert_eq!(shared.transient_lte_abstol, Some(2e-9));
        assert_eq!(shared.transient_timeint_max_timestep, Some(3e-6));
        assert_eq!(shared.transient_nonlinear_max_iterations, Some(7));
    }

    #[test]
    fn xyce_controller_derives_point_global_lte_when_mode_is_omitted() {
        let base = SimulationConfig {
            numerical_policy: Some(crate::config::NumericalPolicy::XYCE),
            ..Default::default()
        };
        assert_eq!(
            base.effective_transient_min_steps_between_breakpoints(),
            None,
            "ERROPTION=0 without authored MINTIMESTEPSBP preserves the prior default"
        );

        let resolved = resolve_simulation_config(
            &base,
            Some(&NetlistSimulationOptions::default()),
            &SimulationConfigOverrides::default(),
        );

        assert_eq!(
            resolved.transient_lte_reference,
            Some(TransientLteReference::PointGlobal)
        );
    }

    #[test]
    fn timeint_lte_settings_are_separate_and_follow_override_precedence() {
        let mut base = SimulationConfig::default();
        base.convergence_config.voltage_reltol = 4.0e-3;
        base.convergence_config.voltage_abstol = 5.0e-6;
        base.convergence_config.current_abstol = 6.0e-12;
        let options = NetlistSimulationOptions {
            timeint_reltol: Some(2.0e-6),
            timeint_abstol: Some(3.0e-9),
            timeint_delmax: Some(4.0e-8),
            timeint_use_device_max_timestep: Some(false),
            transient_lte_reference: Some(TransientLteReference::SignalGlobal),
            abstol: Some(7.0e-12),
            ..Default::default()
        };
        let overrides = SimulationConfigOverrides {
            transient_lte_reltol: Some(8.0e-7),
            transient_lte_abstol: Some(9.0e-10),
            transient_timeint_max_timestep: Some(1.0e-8),
            transient_use_device_max_timestep: Some(true),
            transient_lte_reference: Some(TransientLteReference::SignalLocal),
            ..Default::default()
        };

        let resolved = resolve_simulation_config(&base, Some(&options), &overrides);

        assert_eq!(resolved.transient_lte_reltol, Some(8.0e-7));
        assert_eq!(resolved.transient_lte_abstol, Some(9.0e-10));
        assert_eq!(resolved.transient_timeint_max_timestep, Some(1.0e-8));
        assert_eq!(resolved.transient_use_device_max_timestep, Some(true));
        assert_eq!(
            resolved.transient_lte_reference,
            Some(TransientLteReference::SignalLocal)
        );
        assert_eq!(resolved.convergence_config.voltage_reltol, 4.0e-3);
        assert_eq!(resolved.convergence_config.voltage_abstol, 5.0e-6);
        assert_eq!(resolved.convergence_config.current_abstol, 7.0e-12);
    }

    #[test]
    fn timeint_iteration_control_follows_override_precedence_and_given_semantics() {
        let base = SimulationConfig {
            spice_dialect: SpiceDialect::Xyce,
            ..Default::default()
        };
        let options = NetlistSimulationOptions {
            timeint_error_control: Some(TransientErrorControl::NonlinearIterations),
            timeint_min_steps_between_breakpoints: Some(12),
            timeint_nlmin: Some(2),
            timeint_nlmax: Some(9),
            timeint_min_order: Some(2),
            timeint_max_order: Some(2),
            timeint_timesteps_reversal: Some(true),
            ..Default::default()
        };
        let overrides = SimulationConfigOverrides {
            transient_min_steps_between_breakpoints: Some(20),
            transient_timeint_nlmin: Some(4),
            transient_timeint_nlmax: Some(10),
            transient_timeint_min_order: Some(1),
            transient_timeint_max_order: Some(1),
            transient_timesteps_reversal: Some(false),
            ..Default::default()
        };

        let resolved = resolve_simulation_config(&base, Some(&options), &overrides);
        assert_eq!(
            resolved.resolved_numerical_policy(),
            crate::config::NumericalPolicy::NATIVE
        );
        assert_eq!(
            resolved.resolved_transient_numerical_policy().timestep,
            crate::config::TimestepPolicy::Xyce
        );
        assert_eq!(
            resolved.transient_error_control,
            TransientErrorControl::NonlinearIterations
        );
        assert_eq!(resolved.transient_min_steps_between_breakpoints, Some(20));
        assert_eq!(resolved.transient_timeint_nlmin, 4);
        assert_eq!(resolved.transient_timeint_nlmax, 10);
        assert_eq!(resolved.transient_timeint_min_order, 1);
        assert_eq!(resolved.transient_timeint_max_order, 1);
        assert!(!resolved.transient_timesteps_reversal);
        assert_eq!(
            resolved.effective_transient_min_steps_between_breakpoints(),
            Some(20)
        );

        let implicit = resolve_simulation_config(
            &base,
            Some(&NetlistSimulationOptions {
                timeint_error_control: Some(TransientErrorControl::NonlinearIterations),
                ..Default::default()
            }),
            &SimulationConfigOverrides::default(),
        );
        assert_eq!(implicit.transient_min_steps_between_breakpoints, None);
        assert_eq!(
            implicit.effective_transient_min_steps_between_breakpoints(),
            Some(crate::numerics::integration::XYCE_DEFAULT_MIN_TIME_STEPS_BREAKPOINT)
        );

        let disabled = resolve_simulation_config(
            &base,
            Some(&NetlistSimulationOptions {
                timeint_error_control: Some(TransientErrorControl::NonlinearIterations),
                timeint_min_steps_between_breakpoints: Some(12),
                ..Default::default()
            }),
            &SimulationConfigOverrides {
                transient_min_steps_between_breakpoints: Some(0),
                ..Default::default()
            },
        );
        assert_eq!(disabled.transient_min_steps_between_breakpoints, Some(0));
        assert_eq!(
            disabled.effective_transient_min_steps_between_breakpoints(),
            None,
            "an explicit zero override disables mode-1's implicit ceiling"
        );
    }

    #[test]
    fn transient_nonlinear_settings_are_separate_and_follow_override_precedence() {
        let base = SimulationConfig {
            transient_nonlinear_reltol: Some(1.0e-2),
            transient_nonlinear_abstol: Some(2.0e-6),
            transient_nonlinear_deltaxtol: Some(0.33),
            transient_nonlinear_rhstol: Some(3.0e-2),
            transient_nonlinear_max_iterations: Some(20),
            transient_enforce_device_convergence: Some(true),
            ..Default::default()
        };
        let options = NetlistSimulationOptions {
            nonlin_transient_reltol: Some(4.0e-3),
            nonlin_transient_abstol: Some(5.0e-7),
            nonlin_transient_deltaxtol: Some(0.25),
            nonlin_transient_rhstol: Some(6.0e-3),
            nonlin_transient_maxstep: Some(30),
            nonlin_transient_enforce_device_convergence: Some(false),
            reltol: Some(7.0e-4),
            abstol: Some(8.0e-12),
            timeint_reltol: Some(9.0e-5),
            ..Default::default()
        };
        let overrides = SimulationConfigOverrides {
            transient_nonlinear_reltol: Some(1.0e-3),
            transient_nonlinear_rhstol: Some(2.0e-3),
            transient_nonlinear_max_iterations: Some(40),
            transient_enforce_device_convergence: Some(true),
            ..Default::default()
        };

        let resolved = resolve_simulation_config(&base, Some(&options), &overrides);

        assert_eq!(resolved.transient_nonlinear_reltol, Some(1.0e-3));
        assert_eq!(resolved.transient_nonlinear_abstol, Some(5.0e-7));
        assert_eq!(resolved.transient_nonlinear_deltaxtol, Some(0.25));
        assert_eq!(resolved.transient_nonlinear_rhstol, Some(2.0e-3));
        assert_eq!(resolved.transient_nonlinear_max_iterations, Some(40));
        assert_eq!(resolved.transient_enforce_device_convergence, Some(true));
        assert_eq!(resolved.convergence_config.voltage_reltol, 7.0e-4);
        assert_eq!(resolved.convergence_config.current_abstol, 8.0e-12);
        assert_eq!(resolved.transient_lte_reltol, Some(9.0e-5));
    }

    #[test]
    fn new_breakpoint_stepping_follows_config_precedence() {
        let base = SimulationConfig {
            transient_new_bp_stepping: true,
            ..Default::default()
        };
        let options = NetlistSimulationOptions {
            transient_new_bp_stepping: Some(false),
            ..Default::default()
        };

        let from_deck =
            resolve_simulation_config(&base, Some(&options), &SimulationConfigOverrides::default());
        assert!(!from_deck.transient_new_bp_stepping);

        let overridden = resolve_simulation_config(
            &base,
            Some(&options),
            &SimulationConfigOverrides {
                transient_new_bp_stepping: Some(true),
                ..Default::default()
            },
        );
        assert!(overridden.transient_new_bp_stepping);
    }

    #[test]
    fn explicit_deck_lte_mode_survives_a_dialect_override() {
        let options = NetlistSimulationOptions {
            transient_lte_reference: Some(TransientLteReference::SignalGlobal),
            ..Default::default()
        };
        let overrides = SimulationConfigOverrides {
            spice_dialect: Some(SpiceDialect::Ngspice),
            ..Default::default()
        };

        let resolved =
            resolve_simulation_config(&SimulationConfig::default(), Some(&options), &overrides);

        assert_eq!(resolved.spice_dialect, SpiceDialect::Ngspice);
        assert_eq!(
            resolved.transient_lte_reference,
            Some(TransientLteReference::SignalGlobal)
        );
    }

    #[test]
    fn portable_deck_dialect_resolves_defaults_and_preserves_override_precedence() {
        for (name, dialect) in [
            ("best_available", SpiceDialect::BestAvailable),
            ("ngspice", SpiceDialect::Ngspice),
            ("xyce", SpiceDialect::Xyce),
        ] {
            let netlist = crate::Netlist::parse(&format!(
                "portable policy\n.options rspice_dialect={name}\n.end\n"
            ))
            .unwrap();
            assert!(netlist.diagnostics.is_empty());
            assert_eq!(netlist.options.spice_dialect, Some(dialect));
            let resolved = resolve_simulation_config(
                &SimulationConfig::default(),
                Some(&netlist.options),
                &SimulationConfigOverrides::default(),
            );
            assert_eq!(resolved.spice_dialect, dialect);
            assert_eq!(
                resolved.resolved_numerical_policy(),
                crate::config::NumericalPolicy::NATIVE
            );
            assert_eq!(
                resolved.resolved_transient_lte_reference(),
                TransientLteReference::PredictorLocal
            );
            assert_eq!(
                resolved.resolved_jfet_level2_model(),
                dialect.default_jfet_level2_model()
            );
            assert_eq!(
                resolved.transient_lte_reference,
                Some(dialect.default_transient_lte_reference())
            );
            let overridden = resolve_simulation_config(
                &SimulationConfig::default(),
                Some(&netlist.options),
                &SimulationConfigOverrides {
                    spice_dialect: Some(SpiceDialect::Ngspice),
                    transient_lte_reference: Some(TransientLteReference::SignalGlobal),
                    ..Default::default()
                },
            );
            assert_eq!(overridden.spice_dialect, SpiceDialect::Ngspice);
            assert_eq!(
                overridden.transient_lte_reference,
                Some(TransientLteReference::SignalGlobal)
            );
        }
        for value in ["", "typo", "1", "{1}"] {
            assert!(
                crate::Netlist::parse(&format!(
                    "invalid policy\n.options rspice_dialect={value}\n.end\n"
                ))
                .is_err(),
                "{value}"
            );
        }
    }

    #[test]
    fn deck_digital_delay_type_updates_xspice_policy() {
        let base = SimulationConfig::default();
        let options = NetlistSimulationOptions {
            digital_delay_type: Some(1),
            ..Default::default()
        };

        let resolved =
            resolve_simulation_config(&base, Some(&options), &SimulationConfigOverrides::default());

        assert_eq!(resolved.digital_delay_type, Some(1));
    }

    #[test]
    fn deck_pivot_controls_reach_the_sparse_matrix_policy() {
        let options = NetlistSimulationOptions {
            pivrel: Some(0.125),
            pivtol: Some(2.5e-14),
            ..Default::default()
        };
        let resolved = resolve_simulation_config(
            &SimulationConfig::default(),
            Some(&options),
            &SimulationConfigOverrides::default(),
        );
        assert_eq!(resolved.matrix_pivot_tolerance, 0.125);
        assert_eq!(resolved.matrix_absolute_pivot_tolerance, 2.5e-14);
        assert!(resolved.validate().is_ok());
    }

    #[test]
    fn xyce_numeric_timeint_method_selectors_resolve_through_options() {
        for (spelling, expected) in [
            ("7", IntegrationMethod::Trapezoidal),
            ("ONESTEP", IntegrationMethod::Trapezoidal),
            ("8", IntegrationMethod::Gear2),
        ] {
            let options = NetlistSimulationOptions {
                method: Some(spelling.to_string()),
                ..Default::default()
            };
            let resolved = resolve_simulation_config(
                &SimulationConfig::default(),
                Some(&options),
                &SimulationConfigOverrides::default(),
            );
            assert_eq!(
                resolved.integration_method, expected,
                "{spelling} must select {expected:?}"
            );
        }
    }

    #[test]
    fn deck_gmin_updates_device_junction_floor_not_final_nodal_floor() {
        let base = SimulationConfig::default();
        let options = NetlistSimulationOptions {
            gmin: Some(0.0),
            ..Default::default()
        };

        let resolved =
            resolve_simulation_config(&base, Some(&options), &SimulationConfigOverrides::default());

        assert_eq!(
            resolved.convergence_config.gmin_target,
            base.convergence_config.gmin_target
        );
        assert_eq!(resolved.convergence_config.junction_gmin_target, 0.0);
    }

    #[test]
    fn explicit_trtol_override_wins_over_deck() {
        let base = SimulationConfig::default();
        let options = NetlistSimulationOptions {
            trtol: Some(2.25),
            ..Default::default()
        };
        let overrides = SimulationConfigOverrides {
            transient_trtol: Some(4.5),
            ..Default::default()
        };

        let resolved = resolve_simulation_config(&base, Some(&options), &overrides);

        assert_eq!(resolved.transient_trtol, Some(4.5));
    }

    #[test]
    fn explicit_jfet_level2_model_override_wins_over_base() {
        let base = SimulationConfig::default();
        assert_eq!(
            base.resolved_jfet_level2_model(),
            crate::engine::JfetLevel2Model::ParkerSkellern
        );

        let overrides = SimulationConfigOverrides {
            jfet_level2_model: Some(crate::engine::JfetLevel2Model::XyceModifiedShockley),
            ..Default::default()
        };

        let resolved = resolve_simulation_config(&base, None, &overrides);

        assert_eq!(
            resolved.jfet_level2_model,
            crate::engine::JfetLevel2Model::XyceModifiedShockley
        );
        assert_eq!(
            resolved.resolved_jfet_level2_model(),
            crate::engine::JfetLevel2Model::XyceModifiedShockley
        );
    }

    #[test]
    fn explicit_spice_dialect_selects_ngspice_jfet_level2_model() {
        let base = SimulationConfig::default();
        let overrides = SimulationConfigOverrides {
            spice_dialect: Some(crate::engine::SpiceDialect::Ngspice),
            ..Default::default()
        };

        let resolved = resolve_simulation_config(&base, None, &overrides);

        assert_eq!(resolved.spice_dialect, crate::engine::SpiceDialect::Ngspice);
        assert_eq!(
            resolved.jfet_level2_model,
            crate::engine::JfetLevel2Model::DialectDefault
        );
        assert_eq!(
            resolved.resolved_jfet_level2_model(),
            crate::engine::JfetLevel2Model::ParkerSkellern
        );
    }

    #[test]
    fn explicit_spice_dialect_selects_xyce_jfet_level2_model() {
        let base = SimulationConfig::default();
        let overrides = SimulationConfigOverrides {
            spice_dialect: Some(crate::engine::SpiceDialect::Xyce),
            ..Default::default()
        };

        let resolved = resolve_simulation_config(&base, None, &overrides);

        assert_eq!(resolved.spice_dialect, crate::engine::SpiceDialect::Xyce);
        assert_eq!(
            resolved.jfet_level2_model,
            crate::engine::JfetLevel2Model::DialectDefault
        );
        assert_eq!(
            resolved.resolved_jfet_level2_model(),
            crate::engine::JfetLevel2Model::XyceModifiedShockley
        );
    }

    #[test]
    fn explicit_jfet_level2_model_override_wins_over_spice_dialect() {
        let base = SimulationConfig::default();
        let overrides = SimulationConfigOverrides {
            spice_dialect: Some(crate::engine::SpiceDialect::Xyce),
            jfet_level2_model: Some(crate::engine::JfetLevel2Model::ParkerSkellern),
            ..Default::default()
        };

        let resolved = resolve_simulation_config(&base, None, &overrides);

        assert_eq!(resolved.spice_dialect, crate::engine::SpiceDialect::Xyce);
        assert_eq!(
            resolved.jfet_level2_model,
            crate::engine::JfetLevel2Model::ParkerSkellern
        );
        assert_eq!(
            resolved.resolved_jfet_level2_model(),
            crate::engine::JfetLevel2Model::ParkerSkellern
        );
    }

    #[test]
    fn deck_continuation_ladder_damping_and_solver_reach_the_engine_config() {
        let options = NetlistSimulationOptions {
            gmin_stepping: Some(false),
            source_stepping: Some(false),
            pseudo_transient: Some(false),
            arc_length: Some(true),
            damping_strategy: Some(crate::engine::DampingStrategy::Combined),
            matrix_solver: Some(crate::solver::RealSolverBackend::Klu),
            timeint_min_timestep: Some(2.0e-18),
            ..Default::default()
        };

        let resolved = resolve_simulation_config(
            &SimulationConfig::default(),
            Some(&options),
            &SimulationConfigOverrides::default(),
        );

        assert!(!resolved.convergence_config.gmin_stepping);
        assert!(!resolved.convergence_config.source_stepping);
        assert!(!resolved.convergence_config.pseudo_transient);
        assert!(resolved.convergence_config.arc_length);
        assert_eq!(
            resolved.convergence_config.damping_strategy,
            crate::engine::DampingStrategy::Combined
        );
        assert_eq!(
            resolved.matrix_solver,
            Some(crate::solver::RealSolverBackend::Klu)
        );
        assert_eq!(resolved.min_timestep, 2.0e-18);
    }

    #[test]
    fn a_convergence_preset_still_outranks_the_decks_ladder_and_damping() {
        // The five ladder and damping fields are the entire content of a
        // preset. Resolving them through a base-seeded local would replay the
        // base config over the preset and leave `--convergence-mode` with no
        // effect at all, so this pins the precedence rather than the values.
        let options = NetlistSimulationOptions {
            gmin_stepping: Some(true),
            source_stepping: Some(true),
            pseudo_transient: Some(true),
            arc_length: Some(true),
            damping_strategy: Some(crate::engine::DampingStrategy::Combined),
            ..Default::default()
        };
        let overrides = SimulationConfigOverrides {
            convergence_preset: Some(ConvergencePreset::Fast),
            ..Default::default()
        };

        let resolved =
            resolve_simulation_config(&SimulationConfig::default(), Some(&options), &overrides);

        assert!(!resolved.convergence_config.gmin_stepping);
        assert!(!resolved.convergence_config.source_stepping);
        assert!(!resolved.convergence_config.pseudo_transient);
        assert!(!resolved.convergence_config.arc_length);
        assert_eq!(
            resolved.convergence_config.damping_strategy,
            crate::engine::DampingStrategy::None
        );
    }

    #[test]
    fn the_two_deck_step_ceilings_resolve_onto_their_own_fields() {
        // The transient engine clamps against `max_timestep` and against
        // `transient_timeint_max_timestep` in turn. Resolving either onto the
        // other's field would drop one clamp, so a deck stating one key must
        // leave the other field exactly as the base config had it.
        let both = resolve_simulation_config(
            &SimulationConfig::default(),
            Some(&NetlistSimulationOptions {
                max_timestep: Some(4.0e-9),
                timeint_delmax: Some(7.0e-9),
                ..Default::default()
            }),
            &SimulationConfigOverrides::default(),
        );
        assert_eq!(both.max_timestep, 4.0e-9);
        assert_eq!(both.transient_timeint_max_timestep, Some(7.0e-9));

        let ceiling_only = resolve_simulation_config(
            &SimulationConfig::default(),
            Some(&NetlistSimulationOptions {
                max_timestep: Some(4.0e-9),
                ..Default::default()
            }),
            &SimulationConfigOverrides::default(),
        );
        assert_eq!(ceiling_only.max_timestep, 4.0e-9);
        assert_eq!(ceiling_only.transient_timeint_max_timestep, None);

        let delmax_only = resolve_simulation_config(
            &SimulationConfig::default(),
            Some(&NetlistSimulationOptions {
                timeint_delmax: Some(7.0e-9),
                ..Default::default()
            }),
            &SimulationConfigOverrides::default(),
        );
        assert_eq!(
            delmax_only.max_timestep,
            SimulationConfig::default().max_timestep
        );
        assert_eq!(delmax_only.transient_timeint_max_timestep, Some(7.0e-9));
    }

    #[test]
    fn an_explicit_max_timestep_override_wins_over_the_decks_ceiling() {
        let resolved = resolve_simulation_config(
            &SimulationConfig::default(),
            Some(&NetlistSimulationOptions {
                max_timestep: Some(4.0e-9),
                ..Default::default()
            }),
            &SimulationConfigOverrides {
                max_timestep: Some(1.0e-9),
                ..Default::default()
            },
        );

        assert_eq!(resolved.max_timestep, 1.0e-9);
    }

    #[test]
    fn an_explicit_min_timestep_override_wins_over_the_decks_floor() {
        let options = NetlistSimulationOptions {
            timeint_min_timestep: Some(2.0e-18),
            ..Default::default()
        };
        let overrides = SimulationConfigOverrides {
            min_timestep: Some(5.0e-16),
            ..Default::default()
        };

        let resolved =
            resolve_simulation_config(&SimulationConfig::default(), Some(&options), &overrides);

        assert_eq!(resolved.min_timestep, 5.0e-16);
    }

    #[test]
    fn deck_nonlinear_continuation_mode_propagates_to_engine_config() {
        use crate::config::NonlinearContinuationMode;

        let base = SimulationConfig::default();
        let options = NetlistSimulationOptions {
            nonlinear_continuation: Some(NonlinearContinuationMode::SimultaneousSourceStep),
            ..Default::default()
        };

        let resolved =
            resolve_simulation_config(&base, Some(&options), &SimulationConfigOverrides::default());

        assert_eq!(
            resolved.convergence_config.nonlinear_continuation,
            Some(NonlinearContinuationMode::SimultaneousSourceStep)
        );
    }

    /// Every HDL `.options` key parses and
    /// resolves over the caller's base; the command line's plusargs come
    /// first, and its run directory and delay selection are not replaced.
    #[test]
    fn hdl_options_parse_and_resolve_after_the_command_line() {
        use crate::config::HdlDelaySelect;
        let netlist = crate::Netlist::parse(
            "* hdl options\nR1 a 0 1k\n\
             .options hdlseed=7 hdl_plusargs='+A=1 +B' hdl_delay_select=max\n\
             .options hdl_path_delays=0 hdl_timing_checks=0 hdl_rundir=\"run\" hdl_libmap=\"lib.map\"\n\
             .end\n",
        )
        .expect("the HDL options parse");
        let deck = resolve_simulation_config(
            &SimulationConfig::default(),
            Some(&netlist.options),
            &SimulationConfigOverrides::default(),
        );
        assert_eq!(deck.hdl.seed, 7);
        assert_eq!(deck.hdl.plusargs, ["+A=1", "+B"]);
        assert_eq!(deck.hdl.delay_select, HdlDelaySelect::Max);
        assert!(!deck.hdl.path_delays && !deck.hdl.timing_checks);
        assert_eq!(
            deck.hdl.run_directory.as_deref(),
            Some(std::path::Path::new("run"))
        );
        assert_eq!(
            deck.hdl.library_map.as_deref(),
            Some(std::path::Path::new("lib.map"))
        );

        let mut base = SimulationConfig::default();
        base.hdl.plusargs = vec!["+A=2".into()];
        base.hdl.run_directory = Some("cli".into());
        base.hdl.delay_select = HdlDelaySelect::Min;
        let resolved = resolve_simulation_config(
            &base,
            Some(&netlist.options),
            &SimulationConfigOverrides::default(),
        );
        assert_eq!(resolved.hdl.plusargs, ["+A=2", "+A=1", "+B"]);
        assert_eq!(
            resolved.hdl.run_directory.as_deref(),
            Some(std::path::Path::new("cli"))
        );
        assert_eq!(resolved.hdl.delay_select, HdlDelaySelect::Min);

        // A deck written on Windows names the same directories on every host:
        // a backslash separates them, as in an `.include`, and is kept by the
        // quoted string that carries it.
        let netlist = crate::Netlist::parse(
            "* windows hdl paths\nR1 a 0 1k\n\
             .options hdl_rundir=\"runs\\x\\\" hdl_libmap=\"maps\\lib.map\"\n.end\n",
        )
        .expect("the HDL paths parse");
        let mut base = SimulationConfig::default();
        base.hdl.deck_directory = Some("deck".into());
        let resolved = resolve_simulation_config(
            &base,
            Some(&netlist.options),
            &SimulationConfigOverrides::default(),
        );
        assert_eq!(
            resolved.hdl.run_directory.as_deref(),
            Some(
                ["deck", "runs", "x"]
                    .iter()
                    .collect::<std::path::PathBuf>()
                    .as_path()
            )
        );
        assert_eq!(
            resolved.hdl.library_map.as_deref(),
            Some(
                ["maps", "lib.map"]
                    .iter()
                    .collect::<std::path::PathBuf>()
                    .as_path()
            )
        );

        let error = crate::Netlist::parse("* bad\nR1 a 0 1k\n.options hdlseed=4294967296\n.end\n")
            .expect_err("the seed is 32-bit")
            .to_string();
        assert!(error.contains("HDLSEED"), "{error}");
    }
}
