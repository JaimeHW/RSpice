//! What drives the design the open test runs: every excitation it places,
//! each source as the test drives it, and what a stimulus preview reads.

use super::*;
use crate::simulation::placed_sources::{PlacedRfPort, PlacedSource};
use crate::simulation::plan::AnalysisDraft;
use crate::simulation::stimulus_realize::{PreviewTiming, PreviewVariables};

impl Model {
    /// Every excitation of the design the open test runs, under the test's
    /// own configuration, each source as the test drives it: what Simulate ▸
    /// Stimuli lists and what Corners & sweeps offers.
    #[must_use]
    pub fn test_excitations(&self) -> (Vec<PlacedSource>, Vec<PlacedRfPort>) {
        crate::simulation::placed_sources::test_excitations(
            &self.library_manager,
            &self.workspace,
            &self.schematic,
            self.workspace.plan_execution_projection(
                self.sim_setup.design(),
                &self.library_manager,
                &self.workspace.content.active_view,
                &self.schematic,
            ),
            &self.test_stimuli(),
            self.sim_setup.analysis_plan.as_ref(),
        )
    }

    /// The open test's variables, as its run resolves them: what a preview of
    /// a source reads a field holding a design variable with.
    #[must_use]
    pub fn stimulus_preview_variables(&self) -> PreviewVariables {
        PreviewVariables::of(&self.test_variables()).with_cards(&self.deck_param_cards())
    }

    /// The transient a stimulus preview evaluates against.
    ///
    /// Every omitted waveform field resolves against a stop time, so a
    /// preview has to name one. The open test's first enabled transient is
    /// that one, at the numbers its fields give; a test without a transient
    /// yet gets the setup's own
    /// defaults, which is what a run would use if the user added one and
    /// changed nothing. The test's compatibility dialect and the program a
    /// drawing came from decide whose defaults fill the fields a card leaves
    /// out, as they do for the run.
    #[must_use]
    pub fn stimulus_preview_timing(&self) -> PreviewTiming {
        let settings = self.settings_in_force();
        let authored = settings.analysis_plan.as_ref().and_then(|plan| {
            plan.instances()
                .iter()
                .filter(|instance| instance.enabled())
                .find_map(|instance| match instance.draft() {
                    AnalysisDraft::Transient(setup) => Some(setup.clone()),
                    _ => None,
                })
        });
        let from_analysis = authored.is_some();
        let setup = authored.unwrap_or_default();
        // A time the preview cannot read, an expression of a name the test
        // gives no value, is drawn with the default's and the caption says so
        // rather than naming it the test's.
        let seconds = |text: &str| {
            crate::quantity::parse_engineering_value(text)
                .ok()
                .filter(|time| time.is_finite())
        };
        let written_step = seconds(&setup.step);
        let step = written_step.filter(|time| *time > 0.0);
        let stop = seconds(&setup.stop).filter(|time| *time > 0.0);
        let default = PreviewTiming::default();
        let options = &self.sim_setup.options;
        PreviewTiming {
            tstep: step.unwrap_or(default.tstep),
            tstop: stop.unwrap_or(default.tstop),
            tmax: seconds(&setup.max_step).filter(|time| *time > 0.0),
            automatic_step: written_step == Some(0.0),
            from_analysis,
            unread_stop: from_analysis && stop.is_none(),
            unread_step: from_analysis && step.is_none() && written_step != Some(0.0),
            rules: rspice_core::netlist::SourceRules::new(
                options.compatibility.core_override().unwrap_or_default(),
                options.source_simulator.core_source(),
            ),
            // The seed the run's transient noise block draws with; with the block
            // off, the run draws with the engine's own default seed.
            noise_seed: setup
                .noise
                .enabled
                .then(|| setup.noise.parsed_seed().ok().flatten())
                .flatten(),
            data_files: self.table_files.changes(),
        }
    }
}
