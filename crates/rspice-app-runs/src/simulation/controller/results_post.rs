//! Populating the post-run viewers.
//!
//! After a run completes, seeds each analysis viewer with the data it needs:
//! AC magnitude and phase and the viewers behind them. A transient's spectrum
//! and eye are not seeded here; each is prepared when its sheet is opened.

use super::*;
use crate::state::{RunEvent, SpecializedViewerCacheProvenance};

impl SimulationController {
    pub fn in_flight_specialized_viewer_provenance(
        &self,
        model: &Model,
    ) -> Option<SpecializedViewerCacheProvenance> {
        let run_sequence = self.current_run_id?;
        let run = model.simulation.retained.run_by_sequence(run_sequence)?;
        let source_instance_id = self.current_provenance.as_ref()?.source_instance_id();
        Some(SpecializedViewerCacheProvenance::for_prepared_analysis(
            run.dataset_id,
            source_instance_id,
        ))
    }

    pub fn populate_ac_post_views(
        &self,
        state: &mut impl RunHost,
        frequencies: &[f64],
        waveforms: &std::collections::HashMap<String, crate::simulation::SampledWaveform>,
    ) {
        let mut bode_data = rspice_results_ui::bode::BodeData::new();

        let mut names: Vec<_> = waveforms.keys().cloned().collect();
        names.sort();
        for name in names {
            let Some(waveform) = waveforms.get(&name) else {
                continue;
            };
            let Some(imag) = waveform.y_imag.as_ref() else {
                continue;
            };
            // The engine's own samples, held in memory until the run is stored.
            let Some(values) = waveform.y_values.in_memory() else {
                continue;
            };
            if values.len() != frequencies.len() || imag.len() != frequencies.len() {
                continue;
            }

            bode_data.add_response();
        }

        let owner = self.in_flight_specialized_viewer_provenance(state.model());
        state.apply_run_event(RunEvent::FrequencyResponseReplaced {
            owner,
            bode: bode_data,
        });
    }
}
