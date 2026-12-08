//! What drives the design the open test runs: every excitation it places,
//! each source as the test drives it, and the waveform a source drives.

use rspice_core::netlist::SourceSpec;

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
                self.sim_setup.design_configuration,
                &self.library_manager,
                &self.workspace.content.active_view,
                &self.schematic,
            ),
            &self.test_stimuli(),
            self.sim_setup.analysis_plan.as_ref(),
        )
    }

    /// The engine's own reading of what `source`, a row of
    /// [`Self::test_excitations`], drives in the open test, or why it
    /// cannot be drawn; `None` when the drawing that places it is not held.
    #[must_use]
    pub fn test_source_spec(&self, source: &PlacedSource) -> Option<Result<SourceSpec, String>> {
        let cell_view = source.cell_view.as_ref()?;
        let drawn = self.workspace.schematic_of_root(
            cell_view,
            &self.workspace.content.active_view,
            &self.schematic,
        )?;
        let component = drawn
            .design
            .document()
            .components
            .iter()
            .find(|component| component.id == source.component_id)?;
        let library = &self.workspace.content.stimulus_library;
        // A source inside a cell is shared by every instance of it, so no
        // test chooses for it: it drives as drawn.
        let driven = if source.on_testbench() {
            self.test_stimuli().driven(Some(cell_view), component)
        } else {
            library.driven(component)
        };
        let spec = crate::simulation::stimulus_realize::source_spec(
            &driven,
            crate::simulation::table_route::project_source_data(
                self.workspace.content.project.data_root(),
                library,
            ),
            &self.stimulus_preview_variables(),
        );
        Some(spec.and_then(|spec| {
            crate::simulation::stimulus_realize::preview_defect(&spec).map_or(Ok(spec), Err)
        }))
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
    /// that one; a test without a transient yet gets the setup's own
    /// defaults, which is what a run would use if the user added one and
    /// changed nothing. The test's compatibility dialect and the program a
    /// drawing came from decide whose defaults fill the fields a card leaves
    /// out, as they do for the run.
    #[must_use]
    pub fn stimulus_preview_timing(&self) -> PreviewTiming {
        let authored = self.sim_setup.analysis_plan.as_ref().and_then(|plan| {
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
        let seconds = |text: &str| crate::quantity::parse_engineering_value(text).ok();
        let default = PreviewTiming::default();
        let options = &self.sim_setup.options;
        PreviewTiming {
            tstep: seconds(&setup.step)
                .filter(|step| step.is_finite() && *step > 0.0)
                .unwrap_or(default.tstep),
            tstop: seconds(&setup.stop)
                .filter(|stop| stop.is_finite() && *stop > 0.0)
                .unwrap_or(default.tstop),
            from_analysis,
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
        }
    }
}
