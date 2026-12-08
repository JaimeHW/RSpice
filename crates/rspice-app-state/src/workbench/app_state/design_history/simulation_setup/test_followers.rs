//! Which sources in the open test's design follow each stimulus, read once
//! per change of the design or of which stimuli the library holds.
//!
//! The Stimulus Library's instrument names, on every frame, the sources the
//! open test's run reaches that follow the stimulus on screen. Read from
//! [`Model::test_excitations`] on every frame, that was every placed source
//! of the design copied, and looked up on the testbench one by one, for one
//! count and a list of names. So the answer is kept against what the walk
//! read: the design projection, by identity, or, where the design does not
//! project, the drawing in the editor and the cell view it is read as; and
//! which stimuli the library holds, by id, because a source following one it
//! no longer holds follows nothing.
//!
//! A follower is named by the source and found by its stimulus's id, so a
//! stimulus's values and its name are no part of the answer: an edit of a
//! field, a point or a file, or a rename, walks nothing.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Weak};

use crate::state::CellViewRef;
use crate::state::StimulusLibrary;
use crate::state::stimulus_library::definition::StimulusId;
use crate::state::workspace::DesignProjection;
use crate::workbench::app_state::model::Model;

/// One source the open test's design reaches that follows a stimulus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestFollower {
    /// The source's name.
    pub reference: String,
    /// The occurrence the run reaches it through, as a column states it.
    pub occurrence: String,
}

/// Every stimulus's followers in the open test's design.
#[derive(Debug, Default)]
pub struct TestFollowers {
    followers: HashMap<StimulusId, Arc<[TestFollower]>>,
    none: Arc<[TestFollower]>,
}

impl TestFollowers {
    /// The sources the open test's design reaches that follow `stimulus`, in
    /// the order Simulate ▸ Stimuli lists them.
    #[must_use]
    pub fn of(&self, stimulus: StimulusId) -> Arc<[TestFollower]> {
        Arc::clone(self.followers.get(&stimulus).unwrap_or(&self.none))
    }
}

/// The followers the model last read, and what they were read from. Runtime
/// only: a copy of the model reads its own.
#[derive(Debug, Default)]
pub struct TestFollowersMemo(RefCell<Option<(FollowersKey, Arc<TestFollowers>)>>);

impl Clone for TestFollowersMemo {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// What the walk of the open test's design read.
#[derive(Debug)]
struct FollowersKey {
    design: Walked,
    members: Members,
}

/// The design the walk read.
#[derive(Debug)]
enum Walked {
    /// The design projected: the projection the walk read. Weak, so no later
    /// projection can be minted at its address while it is the key.
    Projected(Weak<DesignProjection>),
    /// It did not, and the walk read the drawing in the editor, as the cell
    /// view in front.
    Drawn { drawing: u64, front: CellViewRef },
}

/// Which stimuli the library held, which is all the walk reads of it.
#[derive(Debug)]
struct Members {
    /// The library's stamp when the ids last matched it: while it stands,
    /// nothing is compared.
    library: u64,
    ids: Vec<StimulusId>,
}

impl Members {
    fn of(library: &StimulusLibrary) -> Self {
        Self {
            library: library.stamp(),
            ids: library.definitions().iter().map(|held| held.id()).collect(),
        }
    }

    /// Whether `library` holds exactly these stimuli, without allocating; a
    /// library whose stimuli only changed their values is taken as this one.
    /// One that only moved them in the list reads as another, which costs a
    /// walk and can never answer wrongly.
    fn hold_in(&mut self, library: &StimulusLibrary) -> bool {
        if self.library == library.stamp() {
            return true;
        }
        let held = library.definitions();
        let same = held.len() == self.ids.len()
            && held
                .iter()
                .zip(&self.ids)
                .all(|(held, id)| held.id() == *id);
        if same {
            self.library = library.stamp();
        }
        same
    }
}

impl FollowersKey {
    fn of(model: &Model, projection: Option<&Arc<DesignProjection>>) -> Self {
        Self {
            design: match projection {
                Some(projection) => Walked::Projected(Arc::downgrade(projection)),
                None => Walked::Drawn {
                    drawing: model.schematic.content_stamp(),
                    front: model.workspace.content.active_view.clone(),
                },
            },
            members: Members::of(&model.workspace.content.stimulus_library),
        }
    }

    fn describes(&mut self, model: &Model, projection: Option<&Arc<DesignProjection>>) -> bool {
        let design = match (&self.design, projection) {
            (Walked::Projected(walked), Some(now)) => {
                std::ptr::eq(walked.as_ptr(), Arc::as_ptr(now))
            }
            (Walked::Drawn { drawing, front }, None) => {
                *drawing == model.schematic.content_stamp()
                    && *front == model.workspace.content.active_view
            }
            _ => false,
        };
        design
            && self
                .members
                .hold_in(&model.workspace.content.stimulus_library)
    }
}

impl Model {
    /// Every stimulus's followers in the open test's design as it stands,
    /// read again only when the design, or which stimuli the library holds,
    /// has changed.
    #[must_use]
    pub fn test_followers(&self) -> Arc<TestFollowers> {
        let projection = self
            .workspace
            .plan_execution_projection(
                self.sim_setup.design_configuration,
                &self.library_manager,
                &self.workspace.content.active_view,
                &self.schematic,
            )
            .ok();
        if let Some((key, followers)) = &mut *self.test_followers_memo.0.borrow_mut()
            && key.describes(self, projection.as_ref())
        {
            return Arc::clone(followers);
        }
        let followers = Arc::new(self.read_test_followers());
        *self.test_followers_memo.0.borrow_mut() = Some((
            FollowersKey::of(self, projection.as_ref()),
            Arc::clone(&followers),
        ));
        followers
    }

    /// One walk of the open test's design.
    fn read_test_followers(&self) -> TestFollowers {
        let (sources, _) = self.test_excitations();
        let mut followers: HashMap<StimulusId, Vec<TestFollower>> = HashMap::new();
        for source in sources {
            let Some(stimulus) = source.follows.stimulus() else {
                continue;
            };
            let occurrence = source.occurrence_label();
            followers.entry(stimulus).or_default().push(TestFollower {
                reference: source.reference,
                occurrence,
            });
        }
        TestFollowers {
            followers: followers
                .into_iter()
                .map(|(stimulus, followers)| (stimulus, Arc::from(followers)))
                .collect(),
            none: Arc::from(Vec::new()),
        }
    }
}
