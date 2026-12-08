//! Who uses each stimulus, read once for each change of what says so.
//!
//! The library's list counts every stimulus's uses on every frame, the
//! instrument and the details panel name the users of the one on screen, and
//! Delete asks about the ones it removes. Each of those is one walk of every
//! placed source in every cell view and of every test's choices, and asked per
//! stimulus per frame it was the library times the design on every pointer
//! move. So the walk is made once, into one index of every stimulus's users,
//! and kept against what it read: the drawings (the one open in the editor and
//! every stored cell view), the tests' choices, and the names the tests are
//! kept under.
//!
//! A use names its stimulus by id, so the index reads nothing of the library:
//! a stimulus's values, its name, a new stimulus, change no use, and walk
//! nothing. A delete does, by giving each follower its own values and dropping
//! each test's choice of it, which moves the drawings and the choices. The
//! project's own stamp answers first; when it has moved, what the walk read
//! is compared, and the stamp is kept when none of it moved.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use rspice_design_model::stimulus::StimulusChoice;

use crate::product::SimulationPlanId;
use crate::state::stimulus_library::definition::StimulusId;
use crate::state::{CellViewRef, ViewType};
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

/// Everything the walk read.
#[derive(Debug)]
struct UseKey {
    /// The project's content when the rest last matched it: while it stands,
    /// nothing else is compared.
    content: u64,
    /// The drawing open in the editor.
    drawing: u64,
    /// The cell view that drawing is read as, while the view in front is a
    /// schematic.
    front: Option<CellViewRef>,
    /// Each stored cell view the walk reads, by its key, with its drawing's
    /// stamp: the one in front is read from the editor instead.
    views: Vec<(String, u64)>,
    /// The key of the cell view in front, which `views` leaves out.
    front_key: Option<String>,
    /// Each test's choices, in the order the project keeps them.
    choices: Vec<(SimulationPlanId, Vec<StimulusChoice>)>,
    /// Each test the setup keeps, by id and name: a test is named in the
    /// index, and one the setup no longer holds chooses nothing.
    tests: Vec<(SimulationPlanId, String)>,
}

impl UseKey {
    fn of(model: &Model) -> Self {
        let content = &model.workspace.content;
        let front = front_view(model).cloned();
        let front_key = front.as_ref().map(CellViewRef::key);
        Self {
            content: content.stamp(),
            drawing: model.schematic.content_stamp(),
            views: walked_views(model, front_key.as_deref())
                .map(|(key, stamp)| (key.clone(), stamp))
                .collect(),
            front,
            front_key,
            choices: content
                .stimulus_choices_by_test()
                .map(|(test, choices)| (test, choices.to_vec()))
                .collect(),
            tests: setup_tests(model)
                .map(|(test, name)| (test, name.to_owned()))
                .collect(),
        }
    }

    /// Whether this key is `model`'s as it stands, without allocating; a
    /// project that moved only where the walk does not read is taken as the
    /// project the key describes.
    fn describes(&mut self, model: &Model) -> bool {
        if self.drawing != model.schematic.content_stamp() || !self.names_tests_of(model) {
            return false;
        }
        let content = model.workspace.content.stamp();
        if self.content == content {
            return true;
        }
        let unmoved = self.front.as_ref() == front_view(model)
            && self.holds_views_of(model)
            && self.holds_choices_of(model);
        if unmoved {
            self.content = content;
        }
        unmoved
    }

    fn names_tests_of(&self, model: &Model) -> bool {
        self.tests.len() == setup_tests(model).count()
            && setup_tests(model)
                .zip(&self.tests)
                .all(|((test, name), (kept, kept_name))| test == *kept && name == kept_name)
    }

    fn holds_views_of(&self, model: &Model) -> bool {
        let views = &model.workspace.content.schematic_buffers;
        self.views.len() == walked_views(model, self.front_key.as_deref()).count()
            && self.views.iter().all(|(key, stamp)| {
                views
                    .get(key)
                    .is_some_and(|view| view.content_stamp() == *stamp)
            })
    }

    fn holds_choices_of(&self, model: &Model) -> bool {
        let mut now = model.workspace.content.stimulus_choices_by_test();
        self.choices.iter().all(|(kept, kept_choices)| {
            now.next()
                .is_some_and(|(test, choices)| test == *kept && choices == kept_choices.as_slice())
        }) && now.next().is_none()
    }
}

/// The cell view the drawing in the editor is read as, while the view in
/// front is a schematic: where [`Model::schematic_documents`] puts it.
fn front_view(model: &Model) -> Option<&CellViewRef> {
    let content = &model.workspace.content;
    matches!(
        content.active_view_type(),
        Some(ViewType::Schematic | ViewType::Testbench)
    )
    .then_some(&content.active_view)
}

/// Each stored cell view the walk reads, by its key, with its drawing's stamp:
/// every one but the view in front, keyed `front`, as
/// [`Model::schematic_documents`] reads them.
fn walked_views<'a>(
    model: &'a Model,
    front: Option<&'a str>,
) -> impl Iterator<Item = (&'a String, u64)> {
    model
        .workspace
        .content
        .schematic_buffers
        .iter()
        .filter(move |(key, _)| !front.is_some_and(|front| front.eq_ignore_ascii_case(key)))
        .map(|(key, view)| (key, view.content_stamp()))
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
        if let Some((key, index)) = &mut *self.stimulus_uses_memo.0.borrow_mut()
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
