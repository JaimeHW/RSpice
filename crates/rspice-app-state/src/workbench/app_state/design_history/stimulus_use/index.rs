//! Who uses each stimulus, read once for each change of the project.
//!
//! The library's list counts every stimulus's uses on every frame, the
//! instrument and the details panel name the users of the one on screen, and
//! Delete asks about the ones it removes. Each of those is one walk of every
//! placed source in every cell view and of every test's choices, and asked per
//! stimulus per frame it was the library times the design on every pointer
//! move. So the walk is made once, into one index of every stimulus's users,
//! and kept against the stamps of everything it read: the project's content
//! (its cell views, its tests' choices and its library), the drawing open in
//! the editor, and the names the tests are kept under. Any of them moving
//! issues a new stamp, and the next reader walks again.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use crate::product::SimulationPlanId;
use crate::state::stimulus_library::definition::StimulusId;
use crate::workbench::app_state::model::Model;

use super::super::TestChoosing;
use super::StimulusUser;

/// Every stimulus's users, as the project stood when it was read.
#[derive(Debug, Default)]
pub struct StimulusUseIndex {
    followers: HashMap<StimulusId, Vec<StimulusUser>>,
    tests: HashMap<StimulusId, Vec<TestChoosing>>,
}

impl StimulusUseIndex {
    /// Every source in every cell view that follows `stimulus`, the drawing
    /// in front first, each cell view's in drawing order.
    #[must_use]
    pub fn followers(&self, stimulus: StimulusId) -> &[StimulusUser] {
        self.followers.get(&stimulus).map_or(&[], Vec::as_slice)
    }

    /// Each test that chooses `stimulus` for sources on its testbench, in the
    /// order the project keeps the tests' setups.
    #[must_use]
    pub fn tests(&self, stimulus: StimulusId) -> &[TestChoosing] {
        self.tests.get(&stimulus).map_or(&[], Vec::as_slice)
    }

    /// How many uses `stimulus` has: each source that follows it, and each
    /// source a test drives with it.
    #[must_use]
    pub fn count(&self, stimulus: StimulusId) -> usize {
        self.followers(stimulus).len()
            + self
                .tests(stimulus)
                .iter()
                .map(|choosing| choosing.sources.len())
                .sum::<usize>()
    }

    /// The name of each source using `stimulus`: those that follow it, then
    /// those tests drive with it.
    pub fn references(&self, stimulus: StimulusId) -> impl Iterator<Item = &str> {
        self.followers(stimulus)
            .iter()
            .map(|user| user.reference.as_str())
            .chain(
                self.tests(stimulus)
                    .iter()
                    .flat_map(|choosing| choosing.sources.iter().map(String::as_str)),
            )
    }
}

/// The index the model last read, and what it was read from. Runtime only:
/// a copy of the model reads its own.
#[derive(Debug, Default)]
pub struct StimulusUseMemo(RefCell<Option<(UseKey, Arc<StimulusUseIndex>)>>);

impl Clone for StimulusUseMemo {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// The stamps of everything the index reads, and the tests' names.
#[derive(Debug, PartialEq, Eq)]
struct UseKey {
    /// The project's content: every stored cell view, each test's choices
    /// and the library.
    content: u64,
    /// The drawing open in the editor.
    drawing: u64,
    /// Each test the setup keeps, by id and name: a test is named in the
    /// index, and one the setup no longer holds chooses nothing.
    tests: Vec<(SimulationPlanId, String)>,
}

impl UseKey {
    fn of(model: &Model) -> Self {
        Self {
            content: model.workspace.content.stamp(),
            drawing: model.schematic.content_stamp(),
            tests: setup_tests(model)
                .map(|(test, name)| (test, name.to_owned()))
                .collect(),
        }
    }

    /// Whether this key is `model`'s as it stands, without allocating.
    fn describes(&self, model: &Model) -> bool {
        self.content == model.workspace.content.stamp()
            && self.drawing == model.schematic.content_stamp()
            && self.tests.len() == setup_tests(model).count()
            && setup_tests(model)
                .zip(&self.tests)
                .all(|((test, name), (kept, kept_name))| test == *kept && name == kept_name)
    }
}

/// Each test the setup keeps, the open one first, with its name.
fn setup_tests(model: &Model) -> impl Iterator<Item = (SimulationPlanId, &str)> {
    let setup = &model.sim_setup;
    setup
        .analysis_plan
        .as_ref()
        .map(|plan| (plan.id(), setup.active_plan_name().as_str()))
        .into_iter()
        .chain(
            setup
                .inactive_plans()
                .iter()
                .map(|plan| (plan.id(), plan.name().as_str())),
        )
}

impl Model {
    /// Every stimulus's users in the project as it stands, read again only
    /// when something it reads has changed.
    #[must_use]
    pub fn stimulus_use_index(&self) -> Arc<StimulusUseIndex> {
        if let Some((key, index)) = &*self.stimulus_uses_memo.0.borrow()
            && key.describes(self)
        {
            return Arc::clone(index);
        }
        let index = Arc::new(self.read_stimulus_uses());
        *self.stimulus_uses_memo.0.borrow_mut() = Some((UseKey::of(self), Arc::clone(&index)));
        index
    }

    /// One walk of every placed source and every test's choices.
    fn read_stimulus_uses(&self) -> StimulusUseIndex {
        #[cfg(any(test, feature = "test-support"))]
        rspice_simulation_contract::cost_probe::record(
            rspice_simulation_contract::cost_probe::Derivation::StimulusUses,
        );
        let mut followers: HashMap<StimulusId, Vec<StimulusUser>> = HashMap::new();
        for (cell_view, document) in self.schematic_documents() {
            for component in &document.components {
                let Some(stimulus) = component.follows else {
                    continue;
                };
                followers.entry(stimulus).or_default().push(StimulusUser {
                    cell_view: cell_view.clone(),
                    component_id: component.id,
                    reference: component.spice_instance_name(),
                    position: component.pos,
                });
            }
        }
        let mut tests: HashMap<StimulusId, Vec<TestChoosing>> = HashMap::new();
        for (test, choices) in self.workspace.content.stimulus_choices_by_test() {
            let Some(name) = self.sim_setup.plan_name(test) else {
                continue;
            };
            for choice in choices {
                let chosen = tests.entry(choice.stimulus).or_default();
                match chosen.last_mut() {
                    Some(last) if last.test == test => {
                        last.sources.push(choice.source_name.clone())
                    }
                    _ => chosen.push(TestChoosing {
                        test,
                        name: name.as_str().to_owned(),
                        sources: vec![choice.source_name.clone()],
                    }),
                }
            }
        }
        StimulusUseIndex { followers, tests }
    }
}
