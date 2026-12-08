//! Which sources in the open test's design follow each stimulus, read once
//! per change of the design or the library.
//!
//! The Stimulus Library's instrument names, on every frame, the sources the
//! open test's run reaches that follow the stimulus on screen. Read from
//! [`Model::test_excitations`] on every frame, that was every placed source
//! of the design copied, and looked up on the testbench one by one, for one
//! count and a list of names. So the answer is kept against what the walk
//! read: the design projection, by identity, and the library's stamp; or,
//! where the design does not project, the stamps of the project and of the
//! drawing in the editor, which the walk reads in its place.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Weak};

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
enum FollowersKey {
    /// The design projected: the projection the walk read, and the library
    /// that says what each source follows. Weak, so no later projection can
    /// be minted at its address while it is the key.
    Projected {
        projection: Weak<DesignProjection>,
        library: u64,
    },
    /// It did not, and the walk read the drawing in the editor: the
    /// project's content, which holds the library, and that drawing.
    Drawn { content: u64, drawing: u64 },
}

impl FollowersKey {
    fn of(model: &Model, projection: Option<&Arc<DesignProjection>>) -> Self {
        match projection {
            Some(projection) => Self::Projected {
                projection: Arc::downgrade(projection),
                library: model.workspace.content.stimulus_library.stamp(),
            },
            None => Self::Drawn {
                content: model.workspace.content.stamp(),
                drawing: model.schematic.content_stamp(),
            },
        }
    }

    fn describes(&self, model: &Model, projection: Option<&Arc<DesignProjection>>) -> bool {
        match (self, projection) {
            (
                Self::Projected {
                    projection,
                    library,
                },
                Some(now),
            ) => {
                std::ptr::eq(projection.as_ptr(), Arc::as_ptr(now))
                    && *library == model.workspace.content.stimulus_library.stamp()
            }
            (Self::Drawn { content, drawing }, None) => {
                *content == model.workspace.content.stamp()
                    && *drawing == model.schematic.content_stamp()
            }
            _ => false,
        }
    }
}

impl Model {
    /// Every stimulus's followers in the open test's design as it stands,
    /// read again only when the design or the library has changed.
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
        if let Some((key, followers)) = &*self.test_followers_memo.0.borrow()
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
