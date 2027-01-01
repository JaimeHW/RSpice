//! Result side effects.
//!
//! What a completed analysis changes beyond the waveforms themselves: the
//! derived viewers that read it, and the `.MEAS` results the log prints.
//! Result values are the Results workspace's to show; the log says what was
//! measured, the way a Spectre log does, and nothing else about them.

use super::*;
use rspice_app_state::workbench::app_state::diagnostic_store::run_notices::failed_measurement;

impl SimulationController {
    /// Echo evaluated `.MEAS` results into the run's log, the way the CLI
    /// prints them — value lines for successes, warnings for failures.
    fn echo_measurements(&self, model: &mut Model, measurements: &[rspice_core::MeasureResult]) {
        if measurements.is_empty() {
            return;
        }
        self.run_line(
            model,
            LogSeverity::Info,
            format!("Measurements ({}):", measurements.len()),
        );
        for m in measurements {
            let failure = match (m.value, m.passed) {
                (Some(value), true) => {
                    let line = format!("  {} = {:.6e}", m.name, value);
                    self.run_line(model, LogSeverity::Info, line);
                    continue;
                }
                (Some(value), false) => format!(
                    "  {} = {:.6e} FAILED ({})",
                    m.name,
                    value,
                    m.error.as_deref().unwrap_or("verification contract failed")
                ),
                (None, _) => format!(
                    "  {} = FAILED ({})",
                    m.name,
                    m.error.as_deref().unwrap_or("unknown")
                ),
            };
            // Counted as Problems counts it: once for every point of a sweep.
            let analysis = self.current_analysis_label.as_deref().unwrap_or_default();
            self.run_finding(model, failure, failed_measurement(analysis, &m.name));
        }
    }

    pub(super) fn apply_result_side_effects(
        &mut self,
        state: &mut impl RunHost,
        result: &crate::simulation::SimulationResult,
    ) {
        use crate::simulation::SimulationResult;

        match result {
            SimulationResult::Transient { measurements, .. } => {
                self.invalidate_transient_post_views(state);
                self.echo_measurements(state.model_mut(), measurements);
            }
            SimulationResult::Stb {
                response,
                measurements,
            } => {
                let frequencies: Vec<_> =
                    response.bode_points.iter().map(|p| p.frequency).collect();
                match SimulationResult::stb_waveforms(response) {
                    Ok(waveforms) => self.populate_ac_post_views(state, &frequencies, &waveforms),
                    Err(error) => self.run_line(state.model_mut(), LogSeverity::Error, error),
                }
                for warning in &response.warnings {
                    self.run_line(state.model_mut(), LogSeverity::Warning, warning.clone());
                }
                self.echo_measurements(state.model_mut(), measurements);
            }
            SimulationResult::Ac {
                frequencies,
                waveforms,
                measurements,
                ..
            }
            | SimulationResult::HarmonicBalance {
                frequencies,
                waveforms,
                measurements,
                ..
            } => {
                self.populate_ac_post_views(state, frequencies, waveforms);
                self.echo_measurements(state.model_mut(), measurements);
            }
            SimulationResult::Qpnoise {
                frequencies,
                waveforms,
                ..
            }
            | SimulationResult::Qpxf {
                frequencies,
                waveforms,
                ..
            }
            | SimulationResult::Qpac {
                frequencies,
                waveforms,
                ..
            }
            | SimulationResult::Qpss {
                frequencies,
                waveforms,
                ..
            } => self.populate_ac_post_views(state, frequencies, waveforms),
            SimulationResult::DcSweep { measurements, .. }
            | SimulationResult::Noise { measurements, .. } => {
                self.echo_measurements(state.model_mut(), measurements);
            }
            SimulationResult::DcOp(op) => {
                self.echo_measurements(state.model_mut(), &op.measurements);
            }
            SimulationResult::PoleZero { .. }
            | SimulationResult::SensitivityStudy { .. }
            | SimulationResult::DcMismatch { .. }
            | SimulationResult::AcMismatch { .. }
            | SimulationResult::TransferFunction { .. }
            | SimulationResult::MonteCarlo { .. }
            | SimulationResult::Parametric { .. }
            | SimulationResult::Corner { .. }
            | SimulationResult::Optimization { .. }
            | SimulationResult::Fft { .. }
            | SimulationResult::MeasurementsOnly { .. } => {}
        }
    }
}
