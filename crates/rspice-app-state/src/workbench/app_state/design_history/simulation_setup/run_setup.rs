//! A run's setup given back to its test, as one step of the test's history.
//!
//! The run keeps the setup it ran; restoring it makes every part of the
//! test what the run ran with, through one plan transaction, recorded as
//! one step that Undo takes back whole. The design is never touched: a run
//! keeps which design it ran, not a copy of it.

use std::sync::Arc;

use super::*;
use crate::product::RunId;
use crate::state::{JudgedAgainst, JudgedAt, KeptSetups, RunChanges};
use rspice_simulation_contract::design_variable::DesignVariable;
use rspice_simulation_contract::run_setup::TestSetup;

impl SetupParts {
    /// Every part of the setup.
    pub const ALL: Self = Self::OPTIONS
        .and(Self::SAVE_POLICY)
        .and(Self::MODEL_FILES)
        .and(Self::PLAN_DATA)
        .and(Self::ANALYSES)
        .and(Self::RUN_SET)
        .and(Self::REFERENCE_PVT)
        .and(Self::DESIGN)
        .and(Self::SOA_CHECKS);
}

impl SetupSnapshot {
    /// Every part of the setup as `setup` holds it, under the project's
    /// shared variables `shared` as they are now.
    fn of_test_setup(setup: &TestSetup, shared: &[DesignVariable]) -> Self {
        let document = &setup.document;
        Self {
            plan: Some((document.source_plan_id, document.source_revision)),
            untouched: false,
            parts: SetupParts::ALL,
            options: Some(Box::new(document.options.clone())),
            save_policy: Some(Box::new(document.save_policy)),
            model_file_choices: Some(document.model_file_choices.clone()),
            plan_data: Some(Some(Box::new(setup.payload_under(shared)))),
            analyses: Some(Box::new(document.analysis_plan.clone())),
            run_set: Some(Box::new(document.run_set.snapshot())),
            reference_pvt: Some(document.reference_pvt),
            design: Some((
                document.simulated_cell.clone(),
                document.design_configuration,
            )),
            soa_checks: Some(document.soa_checks.clone().map(Box::new)),
        }
    }
}

impl Model {
    /// The setup the run `run` ran, read back as its test's, with the run's
    /// name. Refused, in a sentence naming the run, where the run is gone,
    /// no test made it, or its test has since been deleted.
    pub fn run_setup(&self, run: RunId) -> Result<(String, TestSetup), String> {
        let run = self
            .simulation
            .retained
            .run_by_stable_id(run)
            .ok_or("That run is no longer kept.")?;
        let name = run.name().to_owned();
        let kept = run
            .setup
            .as_ref()
            .ok_or_else(|| format!("{name} was not made by a test, so it has no setup."))?;
        let setup =
            TestSetup::read(kept).map_err(|_| format!("{name}'s setup could not be read."))?;
        Ok((name, setup))
    }

    /// Why the run `run`'s setup cannot be given back to its test now, if it
    /// cannot: the run's test has been deleted, the project cannot be
    /// edited, or the test already stands as the run ran it.
    pub fn run_setup_restore_refusal(&self, run: RunId) -> Option<String> {
        self.restorable(run).err()
    }

    /// Whether the design differs from the one the run `run` ran: what it
    /// comes to now, under the configuration the run named, against what the
    /// run kept. `None` where that cannot be said.
    pub fn design_changed_since(&self, run: RunId) -> Option<bool> {
        let kept = self
            .simulation
            .retained
            .run_by_stable_id(run)?
            .setup
            .as_ref()?;
        let ran = kept.design?;
        let setup = TestSetup::read(kept).ok()?;
        let projection = self
            .workspace
            .plan_inspect_design_projection(
                setup.document.design(),
                &self.library_manager,
                &self.workspace.content.active_view,
                &self.schematic,
            )
            .ok()?;
        let now = self.design_as_looked_at(&projection, &setup.payload.stimulus_choices)?;
        Some(now != ran)
    }

    /// Make the test that ran `run` take back the setup the run ran, as one
    /// step of Undo, opening the test first when another is open. The design
    /// is left as it is. Refused in a sentence where
    /// [`Self::run_setup_restore_refusal`] says why.
    pub fn restore_run_setup(&mut self, run: RunId) -> Result<String, String> {
        let (name, setup) = self.restorable(run)?;
        let test = setup.test();
        self.open_test(test)?;
        let before = self.setup_snapshot(SetupParts::ALL);
        let detail = format!("Restored the setup of {name}.");
        let snapshot = SetupSnapshot::of_test_setup(&setup, &self.sim_setup.shared_variables);
        restore(self, test, &snapshot, &detail)?;
        self.record_setup_change(&format!("{name} setup"), before);
        // A stimulus the run read that the project no longer has is kept as
        // the run chose it, and said: the test's next run is refused until
        // another is chosen.
        let missing = self.choices_without_their_stimulus(&setup.payload.stimulus_choices);
        Ok(std::iter::once(detail)
            .chain(missing)
            .collect::<Vec<_>>()
            .join(" "))
    }

    /// Judge again, where the open test, the design or the kept runs have
    /// changed, whether each kept run of the open test computes what a run
    /// of it would now: its setup computes alike, on the design it ran, with
    /// the models it read. Asked once a frame; a frame that changes none of
    /// them reads only where each stood, and one whose design names a table
    /// file nobody has looked at yet leaves the last judgement standing until
    /// somebody has. So does one of a canvas gesture, at whose drop they are
    /// judged.
    pub fn refresh_kept_setups(&mut self) {
        if self.canvas_gesture_in_progress() {
            return;
        }
        let at = self.judged_at();
        let kept_setups = &self.simulation.retained.kept_setups;
        if self.table_files.has_unseen() || kept_setups.made_at(&at) {
            return;
        }
        #[cfg(any(test, feature = "test-support"))]
        rspice_simulation_contract::cost_probe::record(
            rspice_simulation_contract::cost_probe::Derivation::KeptSetups,
        );
        let now = self
            .sim_setup
            .stable_analysis_plan()
            .ok()
            .map(|plan| plan.id())
            .filter(|_| !at.runs.is_empty())
            .and_then(|open| {
                TestSetup::of(
                    &self.sim_setup,
                    &self.workspace.content.simulation_plan_payloads,
                    open,
                )
                .ok()
            });
        let Some(now) = now else {
            self.simulation.retained.kept_setups = KeptSetups::nothing_to_judge(at);
            return;
        };
        let setup = serde_json::to_vec(&now).map_or(0, |written| {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            written.hash(&mut hasher);
            hasher.finish()
        });
        let projection = self.plan_inspect_design_projection().ok();
        let design = projection
            .as_ref()
            .and_then(|projection| self.design_as_looked_at(projection, self.open_test_choices()));
        if self.table_files.has_unseen() {
            return;
        }
        let against = JudgedAgainst {
            setup,
            design,
            models: at.models,
            veriloga: projection.map(|projection| Arc::clone(projection.veriloga_sources())),
            runs: at.runs.clone(),
        };
        let kept_setups = &mut self.simulation.retained.kept_setups;
        if kept_setups.made_against(&against) {
            kept_setups.stand_at(at);
            return;
        }
        let changes = self
            .simulation
            .retained
            .runs
            .iter()
            .filter_map(|run| Some((run.run_id, run.setup.as_ref()?)))
            .filter(|(_, kept)| kept.test == now.test())
            .filter_map(|(run, kept)| {
                let ran = TestSetup::read(kept).ok()?;
                Some((
                    run,
                    RunChanges {
                        // Where either side could not digest its design, a
                        // test that simulates another cell is the only
                        // change that shows.
                        circuit: kept.design.zip(design).map_or_else(
                            || ran.document.simulated_cell != now.document.simulated_cell,
                            |(ran, now)| ran != now,
                        ),
                        test: !rspice_simulation_contract::setup_compare::compute_alike(&ran, &now),
                        models: self.sources_changed(&kept.sources),
                    },
                ))
            })
            .collect();
        self.simulation.retained.kept_setups = KeptSetups::judged(at, against, changes);
    }

    /// Where everything a judgement of the kept runs reads stands now.
    fn judged_at(&self) -> JudgedAt {
        JudgedAt {
            content: self.workspace.content.stamp(),
            drawing: self.schematic.content_stamp(),
            libraries: (
                self.library_manager.content_stamp(),
                self.library_manager.references_stamp(),
            ),
            models: self.model_library_manager.content_stamp(),
            tests: self.sim_setup.setup.content_stamp(),
            tables: self.table_files.stamp(),
            runs: self
                .simulation
                .retained
                .runs
                .iter()
                .filter(|run| run.setup.is_some())
                .map(|run| run.run_id)
                .collect(),
        }
    }

    /// What has changed since the run `run`; `None` where that cannot be
    /// said, as of a deck's run or a run of another test. Of a result of the
    /// host of a live session, their app says it.
    #[must_use]
    pub fn run_changes(&self, run: RunId) -> Option<&RunChanges> {
        match self.live.hosts_results.get(&run) {
            Some(of_the_host) => of_the_host.as_ref(),
            None => self.simulation.retained.kept_setups.changes(run),
        }
    }

    /// [`Self::run_changes`] of the shown run.
    #[must_use]
    pub fn shown_run_changes(&self) -> Option<&RunChanges> {
        self.run_changes(self.simulation.active_run()?.run_id)
    }

    /// Why the values the shown run left on the drawing in front are of
    /// another circuit, in a sentence; `None` while they hold, whatever
    /// became of the test. The sheet and the inspector both ask it. A run
    /// that cannot say what changed is judged by the wiring it was read off.
    #[must_use]
    pub fn shown_values_out_of_date(&self) -> Option<String> {
        let run = self.simulation.active_run()?;
        let shown = format!("Run {}", run.id);
        if let Some(changes) = self.shown_run_changes() {
            return changes
                .of_the_design()
                .then(|| changes.sentence(&shown))
                .flatten();
        }
        let read_off = (self.simulation.source.cross_probe)
            .captured_topology_of(&self.workspace.content.active_view);
        (read_off != Some(self.schematic.topology_version()))
            .then(|| format!("{shown} solved an earlier version of this schematic."))
    }

    /// What has changed since `run`, in a sentence that names it; `None`
    /// when nothing has, and where that cannot be said.
    #[must_use]
    pub fn changed_since(&self, run: &crate::state::SimulationRun) -> Option<String> {
        self.run_changes(run.run_id)?
            .sentence(&format!("Run {}", run.id))
    }

    /// [`Self::changed_since`] the shown run.
    #[must_use]
    pub fn changed_since_shown_run(&self) -> Option<String> {
        self.changed_since(self.simulation.active_run()?)
    }

    /// The run `run`'s name and setup, where its test can take the setup
    /// back now.
    fn restorable(&self, run: RunId) -> Result<(String, TestSetup), String> {
        let (name, setup) = self.run_setup(run)?;
        let test = setup.test();
        if self.sim_setup.plan_name(test).is_none() {
            return Err(format!(
                "The test that made {name} has been deleted, so its setup cannot be restored."
            ));
        }
        if !self.project_open.is_open() {
            return Err(format!(
                "{name}'s setup cannot be restored without an open project."
            ));
        }
        if self.safe_mode.project_read_only() {
            return Err(format!(
                "{name}'s setup cannot be restored while the project is read-only."
            ));
        }
        let now = TestSetup::of(
            &self.sim_setup,
            &self.workspace.content.simulation_plan_payloads,
            test,
        )?;
        if !rspice_simulation_contract::setup_compare::differ(&setup, &now) {
            return Err(format!("The test's setup already matches {name}."));
        }
        Ok((name, setup))
    }
}

#[cfg(test)]
mod tests;
