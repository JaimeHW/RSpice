//! The stimulus a test chooses for a source on its testbench.
//!
//! A choice is part of the test's setup: making, changing or dropping one is
//! one step of the test's setup history, Undo takes it back, and a run made
//! before it is no longer current. The drawing is never changed.

use std::borrow::Cow;

use super::*;
use rspice_design::projection::DesignProjection;
use rspice_design::stimulus_library::definition::StimulusKind;
use rspice_design::stimulus_library::test_choice::{TestStimuli, design_with_stimuli};
use rspice_design_model::stimulus::{StimulusChoice, StimulusId, TestbenchSource};
use rspice_results::run_setup::RunStimulus;

use crate::product::ContentDigest;

/// The page a choice is made on, which names its step of Undo.
const STIMULI_PAGE: &str = "Stimuli";

/// A test that chooses one stimulus for sources on its testbench.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestChoosing {
    /// The test.
    pub test: SimulationPlanId,
    /// The test's name.
    pub name: String,
    /// The sources it drives with the stimulus, by name.
    pub sources: Vec<String>,
}

impl Model {
    /// What drives each source in the open test: the drawing, with the
    /// test's own choices in force on its testbench. The one answer to
    /// "what drives this source in this test".
    #[must_use]
    pub fn test_stimuli(&self) -> TestStimuli<'_> {
        TestStimuli::of_test(
            &self.workspace.content.stimulus_library,
            Cow::Owned(self.plan_root_reference()),
            self.open_test_choices(),
        )
    }

    /// The stimulus choices the open test makes.
    #[must_use]
    pub fn open_test_choices(&self) -> &[StimulusChoice] {
        self.active_plan_revision()
            .and_then(|(test, _)| self.workspace.content.plan_data(test))
            .map_or(&[], |payload| payload.stimulus_choices.as_slice())
    }

    /// What a run of a test making `choices` reads beside the drawing of
    /// `projection`'s design: the design's digest with every stimulus the
    /// run reads and every table file it reads folded in, and the record of
    /// each source that reads a stimulus. The digest is what a run keeps as
    /// the design it ran, and what every check of whether the design changed
    /// since compares.
    #[must_use]
    pub fn design_read(
        &self,
        projection: &DesignProjection,
        choices: &[StimulusChoice],
    ) -> (Option<ContentDigest>, Vec<RunStimulus>) {
        let stimuli = TestStimuli::of_test(
            &self.workspace.content.stimulus_library,
            Cow::Borrowed(projection.root()),
            choices,
        );
        let read = stimuli.stimuli_read(projection);
        let tables = stimuli
            .file_sources(projection)
            .iter()
            .filter_map(|source| {
                let params = rspice_design::parameters::parse_params_string(&source.params);
                let stored = params
                    .get("file")
                    .map_or(source.value.as_str(), String::as_str);
                crate::simulation::table_route::table_fingerprint(
                    stored,
                    self.workspace.content.project.data_root(),
                    self.workspace
                        .content
                        .stimulus_library
                        .stored_data_file(source),
                )
            })
            .collect::<Vec<_>>();
        let design = projection
            .design_digest()
            .map(|design| design_with_stimuli(design, &read, &tables));
        let record = read
            .iter()
            .map(|read| RunStimulus {
                source: read.source.clone(),
                stimulus: read.stimulus.name().to_owned(),
                id: read.stimulus.id().as_uuid(),
                fingerprint: read.stimulus.fingerprint(),
                chosen: read.chosen,
            })
            .collect();
        (design, record)
    }

    /// The design a run of the open test would keep as the one it ran,
    /// by its digest, now.
    #[must_use]
    pub fn test_design_digest(&self) -> Option<ContentDigest> {
        let projection = self.plan_inspect_design_projection().ok()?;
        self.design_read(&projection, self.open_test_choices()).0
    }

    /// Drop from `payload` each stimulus choice this project cannot hold:
    /// one whose stimulus it does not have, or whose source is not a source
    /// drawn where the choice says. Returns a sentence for each dropped.
    pub fn keep_choices_this_project_holds(
        &self,
        payload: &mut rspice_simulation_contract::plan_payload::SimulationPlanPayload,
    ) -> Vec<String> {
        let mut dropped = Vec::new();
        payload.stimulus_choices.retain(|choice| {
            let source_drawn = self
                .workspace
                .schematic_of_root(
                    &choice.source.cell_view,
                    &self.workspace.content.active_view,
                    &self.schematic,
                )
                .is_some_and(|drawn| {
                    drawn.design.document().components.iter().any(|placed| {
                        placed.id == choice.source.component
                            && StimulusKind::of(placed.kind).is_some()
                    })
                });
            let held = self
                .workspace
                .content
                .stimulus_library
                .get(choice.stimulus)
                .is_some();
            if !source_drawn {
                dropped.push(format!(
                    "The test drove {} with {}, but {} is not drawn on {} in this project; the \
                     test drives no source with it.",
                    choice.source_name,
                    choice.stimulus_name,
                    choice.source_name,
                    choice.source.cell_view.cell
                ));
            } else if !held {
                dropped.push(format!(
                    "The test drove {} with {}, which this project does not have; the test \
                     drives {} as drawn.",
                    choice.source_name, choice.stimulus_name, choice.source_name
                ));
            }
            source_drawn && held
        });
        dropped
    }

    /// Each test that chooses `stimulus` for a source, in the order the
    /// project keeps the tests' setups: what deleting the stimulus would
    /// take from them.
    #[must_use]
    pub fn tests_choosing(&self, stimulus: StimulusId) -> Vec<TestChoosing> {
        self.workspace
            .content
            .plans_choosing(stimulus)
            .into_iter()
            .filter_map(|test| {
                let name = self.sim_setup.plan_name(test)?.as_str().to_owned();
                let sources = self
                    .workspace
                    .content
                    .plan_data(test)?
                    .stimulus_choices
                    .iter()
                    .filter(|choice| choice.stimulus == stimulus)
                    .map(|choice| choice.source_name.clone())
                    .collect();
                Some(TestChoosing {
                    test,
                    name,
                    sources,
                })
            })
            .collect()
    }

    /// A sentence for each choice in `choices` whose stimulus the project no
    /// longer has: a run of the test is refused until another is chosen.
    #[must_use]
    pub fn choices_without_their_stimulus(&self, choices: &[StimulusChoice]) -> Vec<String> {
        choices
            .iter()
            .filter(|choice| {
                self.workspace
                    .content
                    .stimulus_library
                    .get(choice.stimulus)
                    .is_none()
            })
            .map(|choice| {
                format!(
                    "It drove {} with {}, which the project no longer has; choose another \
                     stimulus for {} before running.",
                    choice.source_name, choice.stimulus_name, choice.source_name
                )
            })
            .collect()
    }

    /// Make the open test drive the source `component`, drawn on its
    /// testbench, with the stimulus `stimulus`, as one step of the test's
    /// setup history. Returns what was done, or why it was refused with
    /// everything left as it was.
    pub fn choose_test_stimulus(
        &mut self,
        component: u64,
        stimulus: StimulusId,
    ) -> Result<String, String> {
        let (test, source, source_name) = self.testbench_source(component)?;
        let quantity = self.testbench_source_quantity(component);
        let chosen = self
            .workspace
            .content
            .stimulus_library
            .get(stimulus)
            .ok_or_else(|| "The project no longer has that stimulus.".to_owned())?;
        if quantity != Some(chosen.kind()) {
            return Err(format!(
                "{source_name} is a {} source, and '{}' is a {} stimulus. Choose a {} stimulus.",
                quantity.unwrap_or(StimulusKind::Voltage).word(),
                chosen.name(),
                chosen.kind().word(),
                quantity.unwrap_or(StimulusKind::Voltage).word(),
            ));
        }
        let choice = StimulusChoice {
            source,
            stimulus,
            source_name: source_name.clone(),
            stimulus_name: chosen.name().to_owned(),
        };
        let detail = format!(
            "This test drives {source_name} with {}.",
            choice.stimulus_name
        );
        // The pre-run check's summary states the choice for every run, so the
        // Console does not state it a second time here; the caller says it
        // where the choice was made.
        self.commit_plan_payload_unsaid(test, &detail, STIMULI_PAGE, |workspace, test| {
            workspace.content.choose_stimulus(test, choice);
            Ok(())
        })?;
        Ok(detail)
    }

    /// Make the open test drive the source `component` as it is drawn, as
    /// one step of the test's setup history.
    pub fn clear_test_stimulus(&mut self, component: u64) -> Result<String, String> {
        let (test, source, source_name) = self.testbench_source(component)?;
        let detail = format!("This test drives {source_name} as drawn.");
        self.commit_plan_payload(test, &detail, STIMULI_PAGE, |workspace, test| {
            workspace
                .content
                .clear_stimulus_choice(test, &source)
                .map(|_| ())
                .ok_or_else(|| format!("This test already drives {source_name} as drawn."))
        })?;
        Ok(detail)
    }

    /// The open test, and the source `component` drawn on its testbench
    /// with its reference, or why no choice can be made for it.
    fn testbench_source(
        &self,
        component: u64,
    ) -> Result<(crate::product::SimulationPlanId, TestbenchSource, String), String> {
        if self.safe_mode.project_read_only() {
            return Err(
                "The project is read-only, so this test's stimuli cannot be changed.".to_owned(),
            );
        }
        let (test, _) = self
            .active_plan_revision()
            .ok_or_else(|| "Open a test first.".to_owned())?;
        let testbench = self.plan_root_reference();
        let name = self
            .workspace
            .schematic_of_root(
                &testbench,
                &self.workspace.content.active_view,
                &self.schematic,
            )
            .and_then(|root| {
                root.design
                    .document()
                    .components
                    .iter()
                    .find(|placed| placed.id == component)
                    .filter(|placed| StimulusKind::of(placed.kind).is_some())
                    .map(|placed| placed.name.clone())
            })
            .ok_or_else(|| {
                format!(
                    "That source is not drawn on {}, so this test cannot choose its stimulus.",
                    testbench.cell
                )
            })?;
        Ok((
            test,
            TestbenchSource {
                cell_view: testbench,
                component,
            },
            name,
        ))
    }

    /// The quantity the source `component` on the open test's testbench
    /// drives.
    fn testbench_source_quantity(&self, component: u64) -> Option<StimulusKind> {
        let testbench = self.plan_root_reference();
        self.workspace
            .schematic_of_root(
                &testbench,
                &self.workspace.content.active_view,
                &self.schematic,
            )
            .and_then(|root| {
                root.design
                    .document()
                    .components
                    .iter()
                    .find(|placed| placed.id == component)
                    .and_then(|placed| StimulusKind::of(placed.kind))
            })
    }
}

#[cfg(test)]
mod tests;
