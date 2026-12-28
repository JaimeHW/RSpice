//! Small-signal analyses that also run in a WebAssembly worker: gain-phase,
//! pole-zero, stability, sensitivity and control transfer.

// Use the exact SI definitions in all independent thermal-voltage oracles.
// An input profile can select a model convention, but cannot change k or q.
const K_OVER_Q: f64 = 1.380_649e-23 / 1.602_176_634e-19;

#[path = "../common/stop_at_completion.rs"]
mod stop_at_completion;

mod ac_quiet_rows;
mod analysis_numeric_fields;
mod base_resistance_slopes;
mod behavioral_integrals;
mod bjt_excess_phase_transient;
mod control_complex_scalars;
mod control_pole_zero;
mod control_sensitivity;
mod control_transfer_scalars;
mod forward_analyses;
mod frequency_grid_errors;
mod gp_phase_cancellation;
mod gp_phase_regimes;
mod pole_zero_descriptor_rank;
mod pole_zero_high_frequency;
mod pole_zero_public_contract;
mod sensitivity_linear_devices;
mod sensitivity_probe_contract;
mod stability_projection;
mod stb_availability;
mod stb_dc_gain;
mod stb_differential;
mod stb_loopgain;
mod stb_precision;
mod stb_zero_gain;
