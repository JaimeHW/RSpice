//! The stimulus a test chooses for a source on its testbench.
//!
//! A choice is part of the test's setup: making, changing or dropping one is
//! one step of the test's setup history, Undo takes it back, and a run made
//! before it is no longer current. The drawing is never changed.

use std::borrow::Cow;

use super::*;
use rspice_design::projection::DesignProjection;
use rspice_design::stimulus_library::definition::StimulusKind;
use rspice_design::stimulus_library::test_choice::{
    StimulusRead, TestStimuli, design_with_stimuli,
};
use rspice_design_model::stimulus::{StimulusChoice, StimulusId, TestbenchSource};
use rspice_results::run_setup::RunStimulus;

use crate::product::ContentDigest;

/// The page a choice is made on, which names its step of Undo.
const STIMULI_PAGE: &str = "Stimuli";

/// What moved a test's choices when a rename moved its testbench.
const TESTBENCH_RENAMED: &str = "The testbench this test chooses stimuli on was renamed.";

/// What a rename of the cell a test simulates is committed as.
const CELL_RENAMED: &str = "The cell this test simulates was renamed.";

/// Why no choice changes while the project is open read-only.
const READ_ONLY: &str = "The project is read-only, so this test's stimuli cannot be changed.";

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

/// The record a run keeps of each source that reads a stimulus.
fn run_stimuli(read: &[StimulusRead<'_>]) -> Vec<RunStimulus> {
    read.iter()
        .map(|read| RunStimulus {
            source: read.source.clone(),
            stimulus: read.stimulus.name().to_owned(),
            id: read.stimulus.id().as_uuid(),
            fingerprint: read.stimulus.fingerprint(),
            chosen: read.chosen,
        })
        .collect()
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
    /// since compares. Every table file is read from the disk as it is now.
    #[must_use]
    pub fn design_read(
        &self,
        projection: &DesignProjection,
        choices: &[StimulusChoice],
    ) -> (Option<ContentDigest>, Vec<RunStimulus>) {
        let stimuli = self.stimuli_of(projection, choices);
        let read = stimuli.stimuli_read(projection);
        let design = self.design_digest(
            projection,
            &stimuli,
            &read,
            crate::simulation::table_route::named_file_digest,
        );
        (design, run_stimuli(&read))
    }

    /// The record of each source of `projection`'s design that reads a
    /// stimulus in a run of a test making `choices`.
    #[must_use]
    pub fn stimuli_read(
        &self,
        projection: &DesignProjection,
        choices: &[StimulusChoice],
    ) -> Vec<RunStimulus> {
        run_stimuli(
            &self
                .stimuli_of(projection, choices)
                .stimuli_read(projection),
        )
    }

    /// The digest of [`Self::design_read`] for a frame, which asks the disk
    /// nothing: with each table file as it was last looked at. `None` too
    /// while one it reads has not been.
    #[must_use]
    pub(super) fn design_as_looked_at(
        &self,
        projection: &DesignProjection,
        choices: &[StimulusChoice],
    ) -> Option<ContentDigest> {
        let stimuli = self.stimuli_of(projection, choices);
        let read = stimuli.stimuli_read(projection);
        self.design_digest(projection, &stimuli, &read, |path| {
            self.table_files.digest(path)
        })
        .filter(|_| !self.table_files.has_unseen())
    }

    fn stimuli_of<'a>(
        &'a self,
        projection: &'a DesignProjection,
        choices: &'a [StimulusChoice],
    ) -> TestStimuli<'a> {
        TestStimuli::of_test(
            &self.workspace.content.stimulus_library,
            Cow::Borrowed(projection.root()),
            choices,
        )
    }

    /// The digest of `projection`'s design with the stimuli `read` and every
    /// table file, which `held` reads, folded in.
    fn design_digest(
        &self,
        projection: &DesignProjection,
        stimuli: &TestStimuli<'_>,
        read: &[StimulusRead<'_>],
        held: impl Fn(&str) -> Option<ContentDigest>,
    ) -> Option<ContentDigest> {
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
                    &held,
                )
            })
            .collect::<Vec<_>>();
        projection
            .content_digest()
            .map(|design| design_with_stimuli(design, read, &tables))
    }

    /// The design a run of the open test would keep as the one it ran, by
    /// its digest, with each table file as it was last looked at. `None`
    /// where the design does not resolve, and until every table file it
    /// reads has been looked at.
    #[must_use]
    pub fn test_design_digest(&self) -> Option<ContentDigest> {
        let projection = self.plan_inspect_design_projection().ok()?;
        self.design_as_looked_at(&projection, self.open_test_choices())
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
        self.stimulus_use_index().tests(stimulus).to_vec()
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
        self.assign_test_stimulus(&[component], Some(stimulus))
    }

    /// Make the open test drive every source of `components`, each drawn on
    /// its testbench, with `stimulus`, or as drawn for `None`, as one step
    /// of the test's setup history. Returns what was done, or why it was
    /// refused with everything left as it was: nothing changes when any one
    /// source cannot take the stimulus.
    pub fn assign_test_stimulus(
        &mut self,
        components: &[u64],
        stimulus: Option<StimulusId>,
    ) -> Result<String, String> {
        let mut sources = Vec::with_capacity(components.len());
        let mut test = None;
        for &component in components {
            let (plan, source, name) = self.testbench_source(component)?;
            test = Some(plan);
            sources.push((component, source, name));
        }
        let test = test.ok_or_else(|| "Select a source first.".to_owned())?;
        let Some(stimulus) = stimulus else {
            return self.drive_as_drawn(test, sources);
        };
        let chosen = self
            .workspace
            .content
            .stimulus_library
            .get(stimulus)
            .ok_or_else(|| "The project no longer has that stimulus.".to_owned())?;
        let mut choices = Vec::with_capacity(sources.len());
        for (component, source, source_name) in sources {
            let quantity = self.testbench_source_quantity(component);
            if quantity != Some(chosen.kind()) {
                return Err(format!(
                    "{source_name} is a {} source, and '{}' is a {} stimulus. Choose a {} \
                     stimulus.",
                    quantity.unwrap_or(StimulusKind::Voltage).word(),
                    chosen.name(),
                    chosen.kind().word(),
                    quantity.unwrap_or(StimulusKind::Voltage).word(),
                ));
            }
            choices.push(StimulusChoice {
                source,
                stimulus,
                source_name,
                stimulus_name: chosen.name().to_owned(),
            });
        }
        let detail = format!(
            "This test drives {} with {}.",
            listed(choices.iter().map(|choice| choice.source_name.as_str())),
            chosen.name()
        );
        // The pre-run check's summary states the choice for every run, so the
        // Console does not state it a second time here; the caller says it
        // where the choice was made.
        self.commit_plan_payload_unsaid(test, &detail, STIMULI_PAGE, |workspace, test| {
            for choice in choices {
                workspace.content.choose_stimulus(test, choice);
            }
            Ok(())
        })?;
        Ok(detail)
    }

    /// Drop the choices `test` makes for `sources`, each named, as one step
    /// of its setup history; refused when it makes none of them.
    fn drive_as_drawn(
        &mut self,
        test: crate::product::SimulationPlanId,
        sources: Vec<(u64, TestbenchSource, String)>,
    ) -> Result<String, String> {
        let choices = self.open_test_choices();
        let (held, drawn): (Vec<_>, Vec<_>) = sources
            .into_iter()
            .partition(|(_, source, _)| choices.iter().any(|choice| choice.source == *source));
        if held.is_empty() {
            return Err(format!(
                "This test already drives {} as drawn.",
                listed(drawn.iter().map(|(_, _, name)| name.as_str()))
            ));
        }
        let detail = format!(
            "This test drives {} as drawn.",
            listed(held.iter().map(|(_, _, name)| name.as_str()))
        );
        self.commit_plan_payload(test, &detail, STIMULI_PAGE, |workspace, test| {
            for (_, source, _) in &held {
                workspace.content.clear_stimulus_choice(test, source);
            }
            Ok(())
        })?;
        Ok(detail)
    }

    /// Make the open test drive the source `component` on its testbench as
    /// it is drawn, as one step of the test's setup history.
    pub fn clear_test_stimulus(&mut self, component: u64) -> Result<String, String> {
        let testbench = self.plan_root_reference();
        let held = self
            .open_test_choices()
            .iter()
            .find(|choice| {
                choice.source.component == component
                    && choice
                        .source
                        .cell_view
                        .key()
                        .eq_ignore_ascii_case(&testbench.key())
            })
            .map(|choice| choice.source.clone());
        match held {
            Some(source) => self.clear_test_choice(&source),
            None => {
                let (_, _, source_name) = self.testbench_source(component)?;
                Err(format!("This test already drives {source_name} as drawn."))
            }
        }
    }

    /// Drop the open test's choice for `source` as one step of the test's
    /// setup history, whether or not the source is still drawn: the way out
    /// the pre-run check gives for a choice whose source is gone.
    pub fn clear_test_choice(&mut self, source: &TestbenchSource) -> Result<String, String> {
        if let Some(refusal) = self.clear_test_choice_refusal(source) {
            return Err(refusal);
        }
        let (test, _) = self
            .active_plan_revision()
            .ok_or_else(|| "Open a test first.".to_owned())?;
        let held = self
            .open_test_choices()
            .iter()
            .find(|choice| choice.source == *source)
            .cloned()
            .ok_or_else(|| "This test no longer chooses a stimulus for that source.".to_owned())?;
        let drawn = self
            .workspace
            .schematic_of_root(
                &source.cell_view,
                &self.workspace.content.active_view,
                &self.schematic,
            )
            .is_some_and(|drawn| {
                drawn
                    .design
                    .document()
                    .components
                    .iter()
                    .any(|placed| placed.id == source.component)
            });
        let detail = if drawn {
            format!("This test drives {} as drawn.", held.source_name)
        } else {
            format!(
                "This test no longer drives {} with {}.",
                held.source_name, held.stimulus_name
            )
        };
        self.commit_plan_payload(test, &detail, STIMULI_PAGE, |workspace, test| {
            workspace
                .content
                .clear_stimulus_choice(test, source)
                .map(|_| ())
                .ok_or_else(|| "This test no longer chooses a stimulus for that source.".to_owned())
        })?;
        Ok(detail)
    }

    /// Why [`Self::clear_test_choice`] would refuse to drop the open test's
    /// choice for `source`, known before it is asked, or `None` when it
    /// would drop it: a project open read-only, no test open, or a test that
    /// no longer chooses a stimulus for that source.
    #[must_use]
    pub fn clear_test_choice_refusal(&self, source: &TestbenchSource) -> Option<String> {
        if self.safe_mode.project_read_only() {
            return Some(READ_ONLY.to_owned());
        }
        if self.active_plan_revision().is_none() {
            return Some("Open a test first.".to_owned());
        }
        (!self
            .open_test_choices()
            .iter()
            .any(|choice| choice.source == *source))
        .then(|| "This test no longer chooses a stimulus for that source.".to_owned())
    }

    /// Make `choices` the stimulus choices of `test`, for a step outside
    /// the test's own setup history: the library deleting a stimulus the
    /// test chooses, a rename of its testbench, and their Undo and Redo.
    /// The test's revision moves, so its runs are no longer current and the
    /// steps of its own history from before, which hold its choices as they
    /// were, no longer stand: its Undo cannot bring back what the step took.
    pub(crate) fn rewrite_test_choices(
        &mut self,
        test: crate::product::SimulationPlanId,
        choices: &[StimulusChoice],
        detail: &str,
    ) {
        let Some(payload) = self.workspace.content.plan_data_mut(test) else {
            return;
        };
        if payload.stimulus_choices == choices {
            return;
        }
        payload.stimulus_choices = choices.to_vec();
        if let Err(error) = self
            .sim_setup
            .commit_plan_configuration_change(test, detail)
        {
            log::warn!("a test's stimulus choices changed outside its catalog: {error}");
        }
    }

    /// Rewrite the cell every test simulates, and the testbench its stimulus
    /// choices name, as a rename
    /// of a library, a cell or a view, or a cell's move to another library,
    /// rewrites the references it moves with `remap`: in the same step, so
    /// no test is left naming a cell view the project no longer has.
    pub(crate) fn remap_tests(&mut self, remap: impl Fn(&mut CellViewRef)) {
        let simulated = self
            .simulated_by_test()
            .into_iter()
            .filter_map(|(test, was)| {
                let mut is = was.clone();
                remap(&mut is);
                (is != was).then_some((test, is))
            })
            .collect::<Vec<_>>();
        for (test, cell) in simulated {
            self.restore_renamed_cell(test, &cell);
        }
        let moved = self
            .workspace
            .content
            .simulation_plan_payloads
            .iter()
            .filter_map(|record| {
                let mut choices = record.payload.stimulus_choices.clone();
                for choice in &mut choices {
                    remap(&mut choice.source.cell_view);
                }
                (choices != record.payload.stimulus_choices).then_some((record.plan_id, choices))
            })
            .collect::<Vec<_>>();
        for (test, choices) in moved {
            self.rewrite_test_choices(test, &choices, TESTBENCH_RENAMED);
        }
    }

    /// The names of the tests that run `configuration` by their own choice,
    /// not because runs use it, in the order the project lists the tests.
    #[must_use]
    pub fn tests_naming_configuration(
        &self,
        configuration: crate::state::ConfigurationSetId,
    ) -> Vec<String> {
        use rspice_simulation_contract::design_configuration::DesignConfiguration;
        self.sim_setup
            .plan_order()
            .into_iter()
            .filter(|&test| {
                self.sim_setup.design_of_plan(test).is_some_and(|design| {
                    design.configuration == DesignConfiguration::Named(configuration)
                })
            })
            .filter_map(|test| self.sim_setup.plan_name(test))
            .map(|name| name.as_str().to_owned())
            .collect()
    }

    /// The cell each test that names one simulates, by test.
    pub(crate) fn simulated_by_test(&self) -> Vec<(crate::product::SimulationPlanId, CellViewRef)> {
        self.sim_setup
            .plan_order()
            .into_iter()
            .filter_map(|test| {
                let cell = self.sim_setup.design_of_plan(test)?.cell?;
                Some((test, cell.clone()))
            })
            .collect()
    }

    /// Make `cell` the cell `test` simulates, as a rename of that cell and
    /// its Undo or Redo do.
    pub(crate) fn restore_renamed_cell(
        &mut self,
        test: crate::product::SimulationPlanId,
        cell: &CellViewRef,
    ) {
        if let Err(error) =
            self.sim_setup
                .set_plan_simulated_cell(test, Some(cell.clone()), CELL_RENAMED)
        {
            log::warn!("a test did not follow the cell it simulates: {error}");
        }
    }

    /// Put `choices` back as the stimulus choices of `test`, as Undo or Redo
    /// of a rename of its testbench does.
    pub(crate) fn restore_renamed_test_choices(
        &mut self,
        test: crate::product::SimulationPlanId,
        choices: &[StimulusChoice],
    ) {
        self.rewrite_test_choices(test, choices, TESTBENCH_RENAMED);
    }

    /// The name of the run or the design configuration a setup names by
    /// `identity`; `None` where the project holds neither.
    #[must_use]
    pub fn name_outside_a_setup(&self, identity: &str) -> Option<String> {
        if let Some(run) = identity
            .parse()
            .ok()
            .and_then(|run| self.simulation.retained.run_by_stable_id(run))
        {
            return Some(format!("Run {}", run.id));
        }
        let configuration = self
            .workspace
            .content
            .configuration_sets
            .configurations()
            .iter()
            .find(|configuration| configuration.id().to_string() == identity)?;
        Some(configuration.name().to_owned())
    }

    /// The source and the stimulus `choice` names, as the project names
    /// them now: the source by its name on the testbench, the stimulus by
    /// its name in the library; each by the name the choice was made under
    /// when the project no longer has it.
    #[must_use]
    pub fn choice_names(&self, choice: &StimulusChoice) -> (String, String) {
        let source = self
            .workspace
            .schematic_of_root(
                &choice.source.cell_view,
                &self.workspace.content.active_view,
                &self.schematic,
            )
            .and_then(|drawn| {
                drawn
                    .design
                    .document()
                    .components
                    .iter()
                    .find(|placed| placed.id == choice.source.component)
                    .map(|placed| placed.name.clone())
            })
            .unwrap_or_else(|| choice.source_name.clone());
        let stimulus = self
            .workspace
            .content
            .stimulus_library
            .get(choice.stimulus)
            .map_or_else(
                || choice.stimulus_name.clone(),
                |held| held.name().to_owned(),
            );
        (source, stimulus)
    }

    /// The open test, and the source `component` drawn on its testbench
    /// with its reference, or why no choice can be made for it.
    fn testbench_source(
        &self,
        component: u64,
    ) -> Result<(crate::product::SimulationPlanId, TestbenchSource, String), String> {
        if self.safe_mode.project_read_only() {
            return Err(READ_ONLY.to_owned());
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

/// Names as a sentence lists them: `VIN`, `VIN and VREF`, `VIN, VREF and
/// VB`.
fn listed<'a>(names: impl Iterator<Item = &'a str>) -> String {
    let names = names.collect::<Vec<_>>();
    match names.split_last() {
        None => String::new(),
        Some((last, [])) => (*last).to_owned(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

#[cfg(test)]
mod tests;
