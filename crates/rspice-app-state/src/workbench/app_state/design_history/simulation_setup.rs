//! The Simulate setup's own history: each page's committed edit, one step.
//!
//! Every Simulate setup page commits through a plan transaction, and each
//! commit is recorded here as one step holding the parts of the setup it
//! changed, as they were and as they became. Undo makes the parts what they
//! were and Redo what they became, each through a plan transaction of its
//! own, so the plan's revision only moves forward, every check made under the
//! setup it leaves expires, and the plan's receipts are kept.
//!
//! The steps are a history beside the project's design history, not in it:
//! Undo on a Simulate page takes back that page's last setup edit and never a
//! schematic edit, and Undo on the schematic never takes back a setup edit.
//!
//! Each test keeps its own steps, so opening another test and coming back
//! finds them as they were. The tests list keeps steps of its own (a test
//! added, deleted, renamed, moved or enabled), and Undo takes whichever of
//! the open test's newest step and the list's was recorded last. A test's steps stand on the plan revision its
//! last step left: a plan edit made since outside this history refuses the
//! step and says so. What the steps of every test hold together is held to
//! a share of the machine's memory, and the oldest steps go first, so a
//! long session keeps every step the machine can spare and no count cuts it
//! short.

use std::collections::{HashMap, VecDeque};

use super::test_catalog::{TestCatalogHistory, TestCatalogRecord, Way};
use super::*;
use crate::product::SimulationPlanId;
use crate::simulation::plan::{OptionsDialogState, SimulationPlan};
use crate::state::{CellViewRef, UndoSequence, next_undo_sequence};
use rspice_model_library::ModelFileChoice;
use rspice_simulation_contract::design_configuration::DesignConfiguration;
use rspice_simulation_contract::options::SimulationOptions;
use rspice_simulation_contract::output_policy::SimulationSavePolicy;
use rspice_simulation_contract::plan_payload::{
    SimulationPlanPayload, SimulationPlanPayloadRecord,
};
use rspice_simulation_contract::run_set::{ReferencePoint, RunSetSnapshot};
use rspice_simulation_contract::soa_draft::SoaDialogState;

mod run_setup;
mod run_sources;
mod stimulus_choices;
mod test_excitations;
mod test_followers;

pub use run_sources::project_models_read;
pub use stimulus_choices::TestChoosing;
pub use test_followers::{TestFollower, TestFollowers, TestFollowersMemo};

/// Which parts of the setup a step holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetupParts(u16);

impl SetupParts {
    /// The solver options, connect rules among them.
    pub const OPTIONS: Self = Self(1);
    /// What is saved and how it streams.
    pub const SAVE_POLICY: Self = Self(1 << 1);
    /// The model libraries bound to the plan.
    pub const MODEL_FILES: Self = Self(1 << 2);
    /// The plan's design variables, saved outputs, block rules and
    /// specifications.
    pub const PLAN_DATA: Self = Self(1 << 3);
    /// The analyses: each one's settings, name, enablement and place, and
    /// the removed ones.
    pub const ANALYSES: Self = Self(1 << 4);
    /// The run set's corners and sweeps.
    pub const RUN_SET: Self = Self(1 << 5);
    /// The reference process and temperature the nominal run takes.
    pub const REFERENCE_PVT: Self = Self(1 << 6);
    /// The design the plan runs: the cell it simulates and the hierarchy
    /// configuration the cell elaborates under.
    pub const DESIGN: Self = Self(1 << 7);
    /// The safe-operating-area limits the plan checks its transients against.
    pub const SOA_CHECKS: Self = Self(1 << 8);

    #[must_use]
    pub const fn and(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    const fn has(self, part: Self) -> bool {
        self.0 & part.0 != 0
    }
}

/// The parts of the setup one side of a step holds.
#[derive(Debug, Clone)]
pub struct SetupSnapshot {
    plan: Option<(SimulationPlanId, ObjectRevision)>,
    parts: SetupParts,
    options: Option<Box<SimulationOptions>>,
    save_policy: Option<Box<SimulationSavePolicy>>,
    model_file_choices: Option<Vec<ModelFileChoice>>,
    /// The active plan's payload, `None` inside when it owns none.
    plan_data: Option<Option<Box<SimulationPlanPayload>>>,
    analyses: Option<Box<SimulationPlan>>,
    run_set: Option<Box<RunSetSnapshot>>,
    reference_pvt: Option<ReferencePoint>,
    design: Option<(Option<CellViewRef>, DesignConfiguration)>,
    /// The plan's SOA limits, `None` inside when it checks none.
    soa_checks: Option<Option<Box<SoaDialogState>>>,
}

impl SetupSnapshot {
    /// Whether the step holds the plan's payload and nothing else.
    fn holds_only_plan_data(&self) -> bool {
        self.plan_data.is_some()
            && self.options.is_none()
            && self.save_policy.is_none()
            && self.model_file_choices.is_none()
            && self.analyses.is_none()
            && self.run_set.is_none()
            && self.reference_pvt.is_none()
            && self.design.is_none()
            && self.soa_checks.is_none()
    }
}

/// One committed setup edit.
#[derive(Debug, Clone)]
pub struct SimulationSetupRecord {
    description: String,
    plan: SimulationPlanId,
    before: SetupSnapshot,
    after: SetupSnapshot,
    /// Where the step was recorded among every test's steps, oldest lowest.
    order: u64,
    /// Where the step sits in the undo order shared with the drawing,
    /// stamped again each time it is undone or redone.
    sequence: UndoSequence,
    /// About what the step holds in memory.
    bytes: usize,
}

/// Every test's setup steps, each test's its own.
#[derive(Debug, Clone, Default)]
pub(super) struct SetupHistories {
    tests: HashMap<SimulationPlanId, SetupHistory>,
    /// The steps a rename of the design set aside, which hold a test's names
    /// as they are on the rename's other side.
    aside: Vec<SetAside>,
    /// The tests list's own steps.
    pub(super) catalog: TestCatalogHistory,
    /// How many steps were recorded: the order of the next.
    pub(super) recorded: u64,
}

/// The steps of `test` set aside where its setup was the one that revision
/// `left` first held.
#[derive(Debug, Clone)]
struct SetAside {
    test: SimulationPlanId,
    left: ObjectRevision,
    history: SetupHistory,
}

/// Where a rename of the design, its undo or its redo took one test: from
/// revision `from` to `reached`.
#[derive(Debug, Clone, Copy)]
pub(super) struct SetupCrossing {
    pub(super) test: SimulationPlanId,
    pub(super) from: ObjectRevision,
    pub(super) reached: ObjectRevision,
    /// The setup it left, by the revision that first held it.
    pub(super) left: ObjectRevision,
    /// The setup it holds again, when this took back the crossing before it.
    pub(super) back_to: Option<ObjectRevision>,
}

/// One test's setup steps.
#[derive(Debug, Clone, Default)]
struct SetupHistory {
    /// The steps Undo takes, oldest first.
    undo: VecDeque<SimulationSetupRecord>,
    /// The steps Redo takes, the next one last.
    redo: Vec<SimulationSetupRecord>,
    /// The revision the steps stand on: where the last one recorded, undone
    /// or redone left the test's plan.
    at: Option<ObjectRevision>,
}

/// The memory installed where the host cannot say, as a browser cannot: the
/// most a 32-bit browser page can address.
const ADDRESS_SPACE_WITHOUT_A_MACHINE: u64 = 4 << 30;

/// How much of the memory installed the setup steps may hold together: a
/// hundredth, which keeps thousands of steps of an ordinary plan and leaves
/// the rest to the runs.
const SHARE_OF_MEMORY: u64 = 100;

/// What every test's setup steps may hold together on this machine.
pub(super) fn setup_history_budget() -> usize {
    let installed = rspice_simulation::execution::run_memory::machine_memory()
        .map_or(ADDRESS_SPACE_WITHOUT_A_MACHINE, |memory| {
            memory.installed_bytes
        });
    usize::try_from(installed / SHARE_OF_MEMORY).unwrap_or(usize::MAX)
}

impl SetupHistories {
    /// Where `plan`'s steps stand, `None` when it has none.
    fn at(&self, plan: SimulationPlanId) -> Option<ObjectRevision> {
        self.tests.get(&plan).and_then(|history| history.at)
    }

    /// Carry each test's steps past a step of the tests list that moved its
    /// revision, given from and to: what they hold still stands.
    pub(super) fn carry(&mut self, moved: &[(SimulationPlanId, ObjectRevision, ObjectRevision)]) {
        for (plan, from, to) in moved {
            if let Some(history) = self.tests.get_mut(plan)
                && history.at == Some(*from)
            {
                history.at = Some(*to);
            }
        }
    }

    /// The revision that first held the setup `plan` holds at `revision`:
    /// Undo and Redo bring a setup back at a revision of its own.
    pub(super) fn standing(
        &self,
        plan: SimulationPlanId,
        revision: ObjectRevision,
    ) -> ObjectRevision {
        let history = self
            .tests
            .get(&plan)
            .filter(|history| history.at == Some(revision));
        history
            .and_then(|history| match history.undo.back() {
                Some(done) => done.after.plan,
                None => history.redo.last()?.before.plan,
            })
            .map_or(revision, |(_, revision)| revision)
    }

    /// Follow a rename over to its other side: the steps that stand on the
    /// setup a test left are set aside, and those set aside on the setup it
    /// holds again are its own.
    pub(super) fn cross(&mut self, crossings: Vec<SetupCrossing>) {
        for crossing in crossings {
            let test = crossing.test;
            if self.at(test) == Some(crossing.from)
                && let Some(history) = self.tests.remove(&test)
            {
                self.aside.push(SetAside {
                    test,
                    left: crossing.left,
                    history,
                });
            }
            let waiting = self
                .aside
                .iter()
                .position(|aside| aside.test == test && Some(aside.left) == crossing.back_to);
            if let Some(waiting) = waiting {
                let mut history = self.aside.swap_remove(waiting).history;
                history.at = Some(crossing.reached);
                self.tests.insert(test, history);
            }
        }
    }

    /// Forget the steps set aside that no rename `leads_back` to.
    pub(super) fn forget_unreachable(
        &mut self,
        leads_back: impl Fn(SimulationPlanId, ObjectRevision) -> bool,
    ) {
        self.aside
            .retain(|aside| leads_back(aside.test, aside.left));
    }

    /// Drop the oldest steps, whichever test holds them, until every test's
    /// steps together hold no more than `budget` bytes. The newest step is
    /// kept whatever it holds. An undo step is dropped from the oldest end of
    /// its test's list and a redo step from the far end of its, the last it
    /// would redo, so what is left still steps in order.
    pub(super) fn trim(&mut self, budget: usize) {
        /// Who holds a step.
        #[derive(Clone, Copy)]
        enum Holder {
            Test(SimulationPlanId),
            Aside(usize),
            List,
        }
        let mut held: usize = self
            .tests
            .values()
            .chain(self.aside.iter().map(|aside| &aside.history))
            .flat_map(|history| history.undo.iter().chain(&history.redo))
            .map(|record| record.bytes)
            .chain(
                self.catalog
                    .undo
                    .iter()
                    .chain(&self.catalog.redo)
                    .map(|record| record.bytes),
            )
            .sum();
        let newest = self.recorded;
        while held > budget {
            let aside = self.aside.iter().enumerate();
            let oldest = self
                .tests
                .iter()
                .map(|(plan, history)| (Holder::Test(*plan), history))
                .chain(aside.map(|(at, aside)| (Holder::Aside(at), &aside.history)))
                .flat_map(|(holder, history)| {
                    [
                        history.undo.front().map(|step| (step.order, holder, false)),
                        history.redo.first().map(|step| (step.order, holder, true)),
                    ]
                })
                .chain([
                    self.catalog
                        .undo
                        .front()
                        .map(|step| (step.order, Holder::List, false)),
                    self.catalog
                        .redo
                        .first()
                        .map(|step| (step.order, Holder::List, true)),
                ])
                .flatten()
                .filter(|(order, ..)| *order != newest)
                .min_by_key(|(order, ..)| *order);
            let Some((_, holder, redo)) = oldest else {
                break;
            };
            let history = match holder {
                Holder::Test(plan) => self.tests.get_mut(&plan),
                Holder::Aside(at) => self.aside.get_mut(at).map(|aside| &mut aside.history),
                Holder::List => None,
            };
            let dropped = match history {
                Some(history) if redo => {
                    (!history.redo.is_empty()).then(|| history.redo.remove(0).bytes)
                }
                Some(history) => history.undo.pop_front().map(|step| step.bytes),
                None if redo => {
                    (!self.catalog.redo.is_empty()).then(|| self.catalog.redo.remove(0).bytes)
                }
                None => self.catalog.undo.pop_front().map(|step| step.bytes),
            };
            let Some(dropped) = dropped else {
                break;
            };
            held = held.saturating_sub(dropped);
        }
        let holds = |history: &SetupHistory| !history.undo.is_empty() || !history.redo.is_empty();
        self.tests.retain(|_, history| holds(history));
        self.aside.retain(|aside| holds(&aside.history));
    }
}

/// About how many bytes `value` holds: the length of its JSON, which counts
/// every string, list and number it owns.
pub(super) fn held_bytes(value: &impl serde::Serialize) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    // A value JSON cannot spell is counted as far as it got.
    let _ = serde_json::to_writer(&mut count, value);
    count.0
}

impl SetupSnapshot {
    /// About how many bytes this side of a step holds.
    fn bytes(&self) -> usize {
        let run_set = self.run_set.as_deref().map_or(0, |run_set| {
            held_bytes(&run_set.dimensions) + held_bytes(&run_set.composition)
        });
        std::mem::size_of::<Self>()
            + self.options.as_deref().map_or(0, held_bytes)
            + self.model_file_choices.as_ref().map_or(0, held_bytes)
            + self.plan_data.as_ref().map_or(0, held_bytes)
            + self.analyses.as_deref().map_or(0, held_bytes)
            + self.soa_checks.as_ref().map_or(0, held_bytes)
            + run_set
    }
}

impl Model {
    /// Change the payload of `plan_id` through `change`, validated and
    /// committed as one step of the setup's history named for `page`, and
    /// record the plan's receipt. Returns the receipt's line, or why the
    /// change was refused, everything left as it was.
    pub fn commit_plan_payload(
        &mut self,
        plan_id: crate::product::SimulationPlanId,
        detail: &str,
        page: &str,
        change: impl FnOnce(
            &mut crate::state::ProjectWorkspace,
            crate::product::SimulationPlanId,
        ) -> Result<(), String>,
    ) -> Result<(), String> {
        let receipt = self.commit_plan_payload_unsaid(plan_id, detail, page, change)?;
        self.record_plan_receipt(receipt);
        Ok(())
    }

    /// [`Self::commit_plan_payload`], with the receipt returned rather than
    /// recorded: for a change whose fact the pre-run check's summary states,
    /// so the Console states it once.
    pub(crate) fn commit_plan_payload_unsaid(
        &mut self,
        plan_id: crate::product::SimulationPlanId,
        detail: &str,
        page: &str,
        change: impl FnOnce(
            &mut crate::state::ProjectWorkspace,
            crate::product::SimulationPlanId,
        ) -> Result<(), String>,
    ) -> Result<String, String> {
        let step = self.setup_snapshot(SetupParts::PLAN_DATA);
        let mut workspace = self.workspace.clone();
        let mut setup = self.sim_setup.clone();
        let receipt = change(&mut workspace, plan_id)
            .and_then(|()| {
                workspace
                    .content
                    .validate_simulation_configuration()
                    .map_err(|error| error.to_string())
            })
            .and_then(|()| {
                // A change only to what is read from a run leaves the runs
                // current; the plan's model says which changes are.
                setup
                    .commit_active_plan_payload_change(
                        detail.to_owned(),
                        self.workspace.content.plan_data(plan_id),
                        workspace.content.plan_data(plan_id),
                    )
                    .map_err(|error| error.to_string())
            })?;
        self.workspace = workspace;
        self.sim_setup = setup;
        self.record_setup_change(page, step);
        Ok(receipt.status_line())
    }

    /// The `parts` of the setup as they stand, for a commit to record.
    #[must_use]
    pub fn setup_snapshot(&self, parts: SetupParts) -> SetupSnapshot {
        let setup = &self.sim_setup;
        let plan = self.active_plan_revision();
        SetupSnapshot {
            plan,
            parts,
            options: parts
                .has(SetupParts::OPTIONS)
                .then(|| Box::new(setup.options.clone())),
            save_policy: parts
                .has(SetupParts::SAVE_POLICY)
                .then(|| Box::new(setup.save_policy)),
            model_file_choices: parts
                .has(SetupParts::MODEL_FILES)
                .then(|| setup.model_file_choices.clone()),
            plan_data: parts.has(SetupParts::PLAN_DATA).then(|| {
                plan.and_then(|(id, _)| self.workspace.content.plan_data(id))
                    .map(|payload| Box::new(payload.clone()))
            }),
            analyses: parts
                .has(SetupParts::ANALYSES)
                .then(|| setup.analysis_plan.clone().map(Box::new))
                .flatten(),
            run_set: parts
                .has(SetupParts::RUN_SET)
                .then(|| Box::new(setup.run_set.snapshot())),
            reference_pvt: parts
                .has(SetupParts::REFERENCE_PVT)
                .then_some(setup.reference_pvt),
            design: parts
                .has(SetupParts::DESIGN)
                .then(|| (setup.simulated_cell.clone(), setup.design_configuration)),
            soa_checks: parts
                .has(SetupParts::SOA_CHECKS)
                .then(|| setup.soa_checks.clone().map(Box::new)),
        }
    }

    /// Record a committed setup edit, from `before` to the same parts as they
    /// now stand, as one step named `description`. A commit that moved no
    /// plan revision changed nothing and records nothing.
    pub fn record_setup_change(&mut self, description: &str, before: SetupSnapshot) {
        let after = self.setup_snapshot(before.parts);
        let (Some((plan, revision)), Some((plan_before, revision_before))) =
            (after.plan, before.plan)
        else {
            return;
        };
        if plan != plan_before || revision == revision_before {
            return;
        }
        let histories = &mut self.project_design_history.setup;
        histories.recorded += 1;
        let bytes = std::mem::size_of::<SimulationSetupRecord>()
            + description.len()
            + before.bytes()
            + after.bytes();
        let record = SimulationSetupRecord {
            description: description.to_owned(),
            plan,
            before,
            after,
            order: histories.recorded,
            sequence: next_undo_sequence(),
            bytes,
        };
        let history = histories.tests.entry(plan).or_default();
        if history.at != Some(revision_before) {
            // The plan was edited outside this history since its last step,
            // so the steps below describe a setup that no longer stands.
            history.undo.clear();
        }
        history.at = Some(revision);
        history.undo.push_back(record);
        history.redo.clear();
        histories.catalog.redo.clear();
        histories.trim(setup_history_budget());
    }

    /// The active test's setup steps, `None` when it has none.
    fn active_setup_history(&self) -> Option<&SetupHistory> {
        let (plan, _) = self.active_plan_revision()?;
        self.project_design_history.setup.tests.get(&plan)
    }

    /// Whose step Undo would take: the open test's newest setup step or the
    /// tests list's, whichever was recorded last.
    fn next_undo(&self) -> Option<StepOwner> {
        let test = self
            .active_setup_history()
            .and_then(|history| history.undo.back())
            .map(|record| record.order);
        let list = self
            .project_design_history
            .setup
            .catalog
            .undo
            .back()
            .map(|record| record.order);
        newest_owner(test, list, |test, list| list > test)
    }

    /// Whose step Redo would take: the one undone last, which of the two
    /// next ones was recorded first, as Undo takes the newest first.
    fn next_redo(&self) -> Option<StepOwner> {
        let test = self
            .active_setup_history()
            .and_then(|history| history.redo.last())
            .map(|record| record.order);
        let list = self
            .project_design_history
            .setup
            .catalog
            .redo
            .last()
            .map(|record| record.order);
        newest_owner(test, list, |test, list| list < test)
    }

    /// Whether Undo on a Simulate page would take a step.
    #[must_use]
    pub fn can_undo_simulation_setup(&self) -> bool {
        match self.next_undo() {
            Some(StepOwner::Test) => self
                .active_setup_history()
                .and_then(|history| history.undo.back())
                .is_some_and(|record| record.stands(self)),
            Some(StepOwner::List) => self
                .project_design_history
                .setup
                .catalog
                .undo
                .back()
                .is_some_and(|record| record.stands(self, Way::Undo)),
            None => false,
        }
    }

    /// Whether Redo on a Simulate page would take a step.
    #[must_use]
    pub fn can_redo_simulation_setup(&self) -> bool {
        match self.next_redo() {
            Some(StepOwner::Test) => self
                .active_setup_history()
                .and_then(|history| history.redo.last())
                .is_some_and(|record| record.stands(self)),
            Some(StepOwner::List) => self
                .project_design_history
                .setup
                .catalog
                .redo
                .last()
                .is_some_and(|record| record.stands(self, Way::Redo)),
            None => false,
        }
    }

    /// Take a step of the tests list `way`, keeping it where it was when it
    /// could not be taken.
    fn take_tests_list_step(&mut self, way: Way) -> Option<Result<String, String>> {
        let catalog = &mut self.project_design_history.setup.catalog;
        let mut record = match way {
            Way::Undo => catalog.undo.pop_back()?,
            Way::Redo => catalog.redo.pop()?,
        };
        let outcome = record.take(self, way);
        if outcome.is_ok() {
            record.sequence = next_undo_sequence();
        }
        let catalog = &mut self.project_design_history.setup.catalog;
        match (&outcome, way) {
            (Ok(_), Way::Undo) | (Err(_), Way::Redo) => catalog.redo.push(record),
            (Ok(_), Way::Redo) | (Err(_), Way::Undo) => catalog.undo.push_back(record),
        }
        Some(outcome)
    }

    /// Take back the newest step: the open test's newest setup step or the
    /// tests list's. `None` when there is none; otherwise what was undone,
    /// or why it could not be.
    pub fn undo_simulation_setup(&mut self) -> Option<Result<String, String>> {
        if self.next_undo()? == StepOwner::List {
            return self.take_tests_list_step(Way::Undo);
        }
        let (plan, _) = self.active_plan_revision()?;
        let histories = &mut self.project_design_history.setup;
        let mut record = histories.tests.get_mut(&plan)?.undo.pop_back()?;
        let outcome = record.take(self, Direction::Undo);
        let history = self
            .project_design_history
            .setup
            .tests
            .entry(plan)
            .or_default();
        match &outcome {
            Ok(_) => {
                record.sequence = next_undo_sequence();
                history.redo.push(record);
            }
            Err(_) => history.undo.push_back(record),
        }
        Some(outcome)
    }

    /// Take the step undone last again, as [`Self::undo_simulation_setup`].
    pub fn redo_simulation_setup(&mut self) -> Option<Result<String, String>> {
        if self.next_redo()? == StepOwner::List {
            return self.take_tests_list_step(Way::Redo);
        }
        let (plan, _) = self.active_plan_revision()?;
        let histories = &mut self.project_design_history.setup;
        let mut record = histories.tests.get_mut(&plan)?.redo.pop()?;
        let outcome = record.take(self, Direction::Redo);
        let history = self
            .project_design_history
            .setup
            .tests
            .entry(plan)
            .or_default();
        match &outcome {
            Ok(_) => {
                record.sequence = next_undo_sequence();
                history.undo.push_back(record);
            }
            Err(_) => history.redo.push(record),
        }
        Some(outcome)
    }

    /// The active test's setup step Undo would take, while it stands.
    fn setup_undo_step(&self) -> Option<&SimulationSetupRecord> {
        self.active_setup_history()
            .and_then(|history| history.undo.back())
            .filter(|record| record.stands(self))
    }

    /// The active test's setup step Redo would take, while it stands.
    fn setup_redo_step(&self) -> Option<&SimulationSetupRecord> {
        self.active_setup_history()
            .and_then(|history| history.redo.last())
            .filter(|record| record.stands(self))
    }

    /// The tests list's step Undo would take, while it stands.
    fn list_undo_step(&self) -> Option<&TestCatalogRecord> {
        self.project_design_history
            .setup
            .catalog
            .undo
            .back()
            .filter(|record| record.stands(self, Way::Undo))
    }

    /// The tests list's step Redo would take, while it stands.
    fn list_redo_step(&self) -> Option<&TestCatalogRecord> {
        self.project_design_history
            .setup
            .catalog
            .redo
            .last()
            .filter(|record| record.stands(self, Way::Redo))
    }

    /// Where the setup step Undo would take, the open test's or the tests
    /// list's, sits in the undo order shared with the drawing, for
    /// arbitration between the two.
    #[must_use]
    pub fn simulation_setup_undo_sequence(&self) -> Option<UndoSequence> {
        match self.next_undo()? {
            StepOwner::Test => self.setup_undo_step().map(|record| record.sequence),
            StepOwner::List => self.list_undo_step().map(|record| record.sequence),
        }
    }

    /// Where the setup step Redo would take sits in the shared undo order.
    #[must_use]
    pub fn simulation_setup_redo_sequence(&self) -> Option<UndoSequence> {
        match self.next_redo()? {
            StepOwner::Test => self.setup_redo_step().map(|record| record.sequence),
            StepOwner::List => self.list_redo_step().map(|record| record.sequence),
        }
    }

    /// The name of the setup step Undo would take.
    #[must_use]
    pub fn simulation_setup_undo_description(&self) -> Option<&str> {
        match self.next_undo()? {
            StepOwner::Test => self
                .setup_undo_step()
                .map(|record| record.description.as_str()),
            StepOwner::List => self
                .list_undo_step()
                .map(|record| record.description.as_str()),
        }
    }

    /// The name of the setup step Redo would take.
    #[must_use]
    pub fn simulation_setup_redo_description(&self) -> Option<&str> {
        match self.next_redo()? {
            StepOwner::Test => self
                .setup_redo_step()
                .map(|record| record.description.as_str()),
            StepOwner::List => self
                .list_redo_step()
                .map(|record| record.description.as_str()),
        }
    }
}

/// Whose step Undo or Redo takes next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepOwner {
    /// The open test's setup history.
    Test,
    /// The tests list's.
    List,
}

/// Which of the open test's next step and the list's goes first, the
/// list's when `list_first` says so of their orders.
fn newest_owner(
    test: Option<u64>,
    list: Option<u64>,
    list_first: impl Fn(u64, u64) -> bool,
) -> Option<StepOwner> {
    match (test, list) {
        (Some(test), Some(list)) if list_first(test, list) => Some(StepOwner::List),
        (Some(_), _) => Some(StepOwner::Test),
        (None, Some(_)) => Some(StepOwner::List),
        (None, None) => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Undo,
    Redo,
}

impl SimulationSetupRecord {
    /// Whether the plan stands where this step expects it: on the revision
    /// the history's last step left, with no edit made outside it since.
    fn stands(&self, state: &Model) -> bool {
        let at = state.project_design_history.setup.at(self.plan);
        state
            .active_plan_revision()
            .is_some_and(|(plan, revision)| plan == self.plan && at == Some(revision))
            && state.project_open.is_open()
            && !state.safe_mode.project_read_only()
    }

    fn take(&mut self, state: &mut Model, direction: Direction) -> Result<String, String> {
        let (verb, side) = match direction {
            Direction::Undo => ("undone", &self.before),
            Direction::Redo => ("redone", &self.after),
        };
        let description = &self.description;
        if !state.project_open.is_open() {
            return Err(format!(
                "The {description} edit cannot be {verb} without an open project."
            ));
        }
        if state.safe_mode.project_read_only() {
            return Err(format!(
                "The {description} edit cannot be {verb} while the project is read-only."
            ));
        }
        let at = state.project_design_history.setup.at(self.plan);
        match state.active_plan_revision() {
            Some((plan, revision)) if plan == self.plan && at == Some(revision) => {}
            Some((plan, _)) if plan == self.plan => {
                return Err(format!(
                    "The {description} edit cannot be {verb} because the test changed since."
                ));
            }
            _ => {
                return Err(format!(
                    "The {description} edit cannot be {verb} while another test is active."
                ));
            }
        }
        let past = match direction {
            Direction::Undo => "Undid",
            Direction::Redo => "Redid",
        };
        let detail = format!("{past} the {description} edit.");
        restore(state, self.plan, side, &detail)?;
        let revision = state.active_plan_revision().map(|(_, revision)| revision);
        state
            .project_design_history
            .setup
            .tests
            .entry(self.plan)
            .or_default()
            .at = revision;
        Ok(detail)
    }
}

/// Make the parts `side` holds the plan's again, through one plan
/// transaction, adopted only once every part and the transaction succeeded.
fn restore(
    state: &mut Model,
    plan: SimulationPlanId,
    side: &SetupSnapshot,
    detail: &str,
) -> Result<(), String> {
    let mut setup = state.sim_setup.clone();
    // Ahead of the options, which state its temperature again.
    if let Some(point) = side.reference_pvt {
        setup.set_reference_pvt(point.temperature_celsius)?;
    }
    if let Some(options) = &side.options {
        setup.commit_options(options);
        setup.session.options_draft = OptionsDialogState::from_options(options);
    }
    if let Some(policy) = &side.save_policy {
        setup.save_policy = **policy;
    }
    if let Some(choices) = &side.model_file_choices {
        setup.model_file_choices.clone_from(choices);
    }
    if let Some(run_set) = &side.run_set {
        setup.run_set.restore_snapshot((**run_set).clone());
    }
    if let Some((cell, configuration)) = &side.design {
        setup.simulated_cell.clone_from(cell);
        setup.design_configuration = *configuration;
    }
    if let Some(limits) = &side.soa_checks {
        setup.soa_checks = limits.as_deref().cloned();
    }
    let workspace = match &side.plan_data {
        Some(payload) => {
            let mut workspace = state.workspace.clone();
            let records = &mut workspace.content.simulation_plan_payloads;
            match (
                records.iter().position(|record| record.plan_id == plan),
                payload,
            ) {
                (Some(index), Some(payload)) => records[index].payload = (**payload).clone(),
                (Some(index), None) => {
                    records.remove(index);
                }
                (None, Some(payload)) => records.push(SimulationPlanPayloadRecord {
                    plan_id: plan,
                    payload: (**payload).clone(),
                }),
                (None, None) => {}
            }
            workspace
                .content
                .validate_simulation_configuration()
                .map_err(|error| error.to_string())?;
            Some(workspace)
        }
        None => None,
    };
    // The analyses commit with the plan's revision, which stamps them, so
    // they are the transaction itself when the step holds them.
    let receipt = match &side.analyses {
        Some(analyses) => {
            setup
                .validate_plan_catalog()
                .map_err(|error| error.to_string())?;
            setup
                .stable_analysis_plan_mut()?
                .restore_analyses(analyses, detail)
                .map_err(|error| error.to_string())?
        }
        // A step that held only the plan's payload commits as that payload
        // change does, so undoing an output's edit leaves the runs as
        // current as the edit did.
        None if side.holds_only_plan_data() => setup
            .commit_active_plan_payload_change(
                detail,
                state.workspace.content.plan_data(plan),
                workspace
                    .as_ref()
                    .and_then(|workspace| workspace.content.plan_data(plan)),
            )
            .map_err(|error| error.to_string())?,
        None => setup
            .commit_active_plan_configuration_change(detail)
            .map_err(|error| error.to_string())?,
    };
    state.sim_setup = setup;
    if let Some(workspace) = workspace {
        state.workspace = workspace;
    }
    state.record_plan_receipt(receipt.status_line());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::simulation::plan::AnalysisDraft;

    fn model() -> Model {
        Model::session_start()
    }

    /// The active test's transient stop, as its plan holds it.
    fn stop(model: &Model) -> String {
        model
            .sim_setup
            .stable_analysis_plan()
            .expect("the plan resolves")
            .instances()
            .iter()
            .find_map(|instance| match instance.draft() {
                AnalysisDraft::Transient(setup) => Some(setup.stop.clone()),
                _ => None,
            })
            .expect("the plan holds a transient")
    }

    /// The transient's stop set to `stop`, as the Analyses page commits a
    /// field it lets go of: one step.
    fn set_stop(model: &mut Model, stop: &str) {
        let step = model.setup_snapshot(SetupParts::ANALYSES);
        let plan = model
            .sim_setup
            .stable_analysis_plan_mut()
            .expect("the plan resolves");
        let transient = plan
            .instances()
            .iter()
            .find(|instance| matches!(instance.draft(), AnalysisDraft::Transient(_)))
            .expect("the plan holds a transient")
            .id();
        plan.edit(transient, |draft| {
            if let AnalysisDraft::Transient(setup) = draft {
                stop.clone_into(&mut setup.stop);
            }
        })
        .expect("the transient takes its stop time");
        model.record_setup_change("Analyses", step);
    }

    /// The active test's relative tolerance set to `reltol`, as the Solver
    /// page commits it: one step.
    fn set_reltol(model: &mut Model, reltol: f64) {
        let step = model.setup_snapshot(SetupParts::OPTIONS);
        let mut options = model.sim_setup.options.clone();
        options.reltol = reltol;
        model.sim_setup.commit_options(&options);
        model
            .sim_setup
            .commit_active_plan_configuration_change("relative tolerance")
            .expect("the plan takes the options");
        model.record_setup_change("Solver", step);
    }

    fn undo(model: &mut Model) {
        model
            .undo_simulation_setup()
            .expect("a step to undo")
            .expect("the step is undone");
    }

    fn redo(model: &mut Model) {
        model
            .redo_simulation_setup()
            .expect("a step to redo")
            .expect("the step is redone");
    }

    #[test]
    fn undo_after_forty_edits_still_reaches_the_first() {
        let mut model = model();
        let drawn = stop(&model);
        for edit in 1..=40 {
            set_stop(&mut model, &format!("{edit}n"));
        }
        assert_eq!(stop(&model), "40n");

        for _ in 1..40 {
            undo(&mut model);
        }
        assert_eq!(stop(&model), "1n", "thirty-nine Undos leave the first edit");
        undo(&mut model);
        assert_eq!(
            stop(&model),
            drawn,
            "the fortieth takes the first edit back"
        );
        assert!(
            !model.can_undo_simulation_setup(),
            "and nothing stands before it"
        );
        for _ in 1..=40 {
            redo(&mut model);
        }
        assert_eq!(stop(&model), "40n", "Redo makes every edit again");
    }

    #[test]
    fn switching_tests_keeps_each_tests_own_history() {
        let mut model = model();
        let (first, _) = model.active_plan_revision().expect("a test is open");
        let drawn = model.sim_setup.options.reltol;
        set_reltol(&mut model, 2e-3);
        set_reltol(&mut model, 3e-3);
        undo(&mut model);
        assert_eq!(model.sim_setup.options.reltol, 2e-3);

        let second = model
            .sim_setup
            .create_plan("Second")
            .expect("a second test opens");
        let second_drawn = model.sim_setup.options.reltol;
        assert!(
            !model.can_undo_simulation_setup(),
            "a new test has no steps of its own"
        );
        set_reltol(&mut model, 5e-3);

        model
            .sim_setup
            .activate_plan(first)
            .expect("the first test opens again");
        assert!(model.can_redo_simulation_setup(), "its undone step waits");
        redo(&mut model);
        assert_eq!(model.sim_setup.options.reltol, 3e-3);
        undo(&mut model);
        undo(&mut model);
        assert_eq!(
            model.sim_setup.options.reltol, drawn,
            "both of its steps are taken back"
        );
        assert!(!model.can_undo_simulation_setup());

        model
            .sim_setup
            .activate_plan(second)
            .expect("the second test opens again");
        assert_eq!(model.sim_setup.options.reltol, 5e-3);
        undo(&mut model);
        assert_eq!(
            model.sim_setup.options.reltol, second_drawn,
            "the second test's own step is taken back"
        );
        assert!(!model.can_undo_simulation_setup());
    }

    /// A step of `plan` holding `bytes`, recorded `order`th.
    fn step(plan: SimulationPlanId, order: u64, bytes: usize) -> SimulationSetupRecord {
        let side = SetupSnapshot {
            plan: None,
            parts: SetupParts(0),
            options: None,
            save_policy: None,
            model_file_choices: None,
            plan_data: None,
            analyses: None,
            run_set: None,
            reference_pvt: None,
            design: None,
            soa_checks: None,
        };
        SimulationSetupRecord {
            description: String::new(),
            plan,
            before: side.clone(),
            after: side,
            order,
            sequence: order,
            bytes,
        }
    }

    /// The order of every step `histories` holds for `plan`: those to undo,
    /// then those to redo.
    fn orders(histories: &SetupHistories, plan: SimulationPlanId) -> (Vec<u64>, Vec<u64>) {
        histories
            .tests
            .get(&plan)
            .map_or_else(Default::default, |history| {
                (
                    history.undo.iter().map(|step| step.order).collect(),
                    history.redo.iter().map(|step| step.order).collect(),
                )
            })
    }

    #[test]
    fn the_oldest_steps_go_first_whichever_test_holds_them() {
        let (first, second) = (SimulationPlanId::new(), SimulationPlanId::new());
        let mut histories = SetupHistories::default();
        // The first test made steps 1, 3 and 5 and took 5 and 3 back; the
        // second made steps 2, 4 and 6, the newest.
        let first_steps = histories.tests.entry(first).or_default();
        first_steps.undo.push_back(step(first, 1, 10));
        first_steps
            .redo
            .extend([step(first, 5, 10), step(first, 3, 10)]);
        let second_steps = histories.tests.entry(second).or_default();
        second_steps
            .undo
            .extend([2, 4, 6].map(|order| step(second, order, 10)));
        histories.recorded = 6;

        histories.trim(60);
        assert_eq!(orders(&histories, first), (vec![1], vec![5, 3]));
        assert_eq!(orders(&histories, second), (vec![2, 4, 6], vec![]));

        histories.trim(40);
        assert_eq!(
            orders(&histories, first),
            (vec![], vec![5, 3]),
            "step 1 goes first"
        );
        assert_eq!(
            orders(&histories, second),
            (vec![4, 6], vec![]),
            "then step 2, in the other test"
        );

        histories.trim(20);
        assert_eq!(orders(&histories, second), (vec![6], vec![]));
        assert_eq!(
            orders(&histories, first),
            (vec![], vec![3]),
            "a redo list loses the step it would redo last"
        );

        histories.trim(0);
        assert!(!histories.tests.contains_key(&first));
        assert_eq!(
            orders(&histories, second),
            (vec![6], vec![]),
            "the newest step stays whatever it holds"
        );
    }
}
