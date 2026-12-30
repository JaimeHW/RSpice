//! Following somebody in the live session: this window shows what is on their
//! screen until the person here goes on by themselves.

use rspice_cloud_live::{Point, Uuid, View};

use crate::product::RunId;

/// What this window shows, as only the application as a whole can tell.
#[derive(Clone, Debug, PartialEq)]
pub struct OnScreen {
    /// The page in front and the part of it on screen, in the words that the
    /// window of a follower understands.
    pub view: View,
    /// What the list of people says of it. A drawing says itself.
    pub says: Option<String>,
    /// The run whose result is in front.
    pub run: Option<RunId>,
    /// Where the pointer is, unless it is on a drawing.
    pub pointer: Option<Point>,
    /// How often this person has pressed.
    pub presses: u32,
    /// How the window is arranged around the page, in the words that the
    /// window of a follower understands.
    pub window: Option<String>,
    pub stand: Stand,
}

/// How this window stands, as far as only the person here changes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stand {
    /// The page in front.
    pub page: String,
    /// The zoom and the pan of the drawing in front.
    pub camera: Option<(f64, (f64, f64))>,
    /// The size of the canvas that shows it.
    pub canvas: Option<(f32, f32)>,
    /// The next steps of Undo and Redo.
    pub steps: [Option<u64>; 6],
    /// Something is being drawn, dragged or typed.
    pub in_hand: bool,
}

/// How the window took what the person who is followed looks at.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Followed {
    Shown,
    /// It is not here yet.
    NotHere,
    /// The window cannot leave what it shows, and has said why.
    Refused,
}

/// For so many frames a page that came to the front, or whose project changed,
/// still arranges itself: a drawing fits its sheet, and a result picks the
/// graph it opens with.
const ARRANGES: u8 = 4;

/// Somebody who is followed.
pub(super) struct Following {
    pub account: Uuid,
    /// What of theirs this window shows.
    shown: Option<View>,
    /// How this window stood once it showed that.
    stood: Option<Stand>,
    arranges: u8,
    /// What they look at is not here yet.
    pub waits: bool,
    /// How their window was arranged when this one took it over last.
    pub window: Option<String>,
}

impl Following {
    pub const fn new(account: Uuid) -> Self {
        Self {
            account,
            shown: None,
            stood: None,
            arranges: 0,
            waits: false,
            window: None,
        }
    }

    pub const fn shown(&self) -> Option<&View> {
        self.shown.as_ref()
    }

    /// Whether the person here has gone on by themselves since
    /// [`Self::stands`]. What the others do comes in between the two.
    pub fn moved(&mut self, now: &Stand) -> bool {
        let Some(stood) = &self.stood else {
            return false;
        };
        if now.in_hand && !stood.in_hand || now.steps != stood.steps {
            return true;
        }
        if self.arranges > 0 {
            self.arranges -= 1;
            self.shown = None;
            return false;
        }
        if now.page != stood.page {
            return true;
        }
        if now.canvas != stood.canvas {
            // The window or a dock got another size, and the drawing with it.
            self.shown = None;
            return false;
        }
        now.camera != stood.camera
    }

    /// The project here changed under the window, which may now show something
    /// else in place of what is gone.
    pub const fn settles(&mut self) {
        self.arranges = ARRANGES;
    }

    /// What this window has to show now that `theirs` is on the other screen,
    /// unless it does already.
    pub fn next(&mut self, theirs: &View) -> Option<View> {
        if self.shown.as_ref() == Some(theirs) {
            return None;
        }
        self.shown = Some(theirs.clone());
        self.shown.clone()
    }

    /// This window stands so now. `how` is how it took what [`Self::next`]
    /// gave.
    pub fn stands(&mut self, now: Stand, how: Option<Followed>) {
        if let Some(how) = how {
            self.waits = how == Followed::NotHere;
            if self.waits {
                self.shown = None;
            } else if self.stood.as_ref().map(|stood| &stood.page) != Some(&now.page) {
                self.arranges = ARRANGES;
            }
        }
        self.stood = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(document: &str, x: f32) -> View {
        View {
            document: document.to_owned(),
            x,
            y: 0.0,
            width: 10.0,
            height: 10.0,
        }
    }

    fn stand(page: &str, pan: f64) -> Stand {
        Stand {
            page: page.to_owned(),
            camera: Some((1.0, (pan, 0.0))),
            canvas: Some((800.0, 600.0)),
            ..Stand::default()
        }
    }

    /// Somebody at "a", shown here once the page has arranged itself.
    fn followed() -> Following {
        let mut following = Following::new(Uuid::from_u128(1));
        assert!(following.next(&view("a", 0.0)).is_some());
        following.stands(stand("a", 0.0), Some(Followed::Shown));
        for _ in 0..ARRANGES {
            assert!(!following.moved(&stand("a", 50.0)), "it fits its sheet");
            assert!(following.next(&view("a", 0.0)).is_some());
            following.stands(stand("a", 0.0), Some(Followed::Shown));
        }
        following
    }

    #[test]
    fn following_goes_on_while_only_the_other_person_moves() {
        let mut following = followed();
        assert!(!following.moved(&stand("a", 0.0)));
        assert!(following.next(&view("a", 0.0)).is_none(), "nothing new");
        assert!(following.next(&view("a", 5.0)).is_some());
        following.stands(stand("a", 5.0), Some(Followed::Shown));
        assert!(!following.moved(&stand("a", 5.0)));

        let resized = Stand {
            canvas: Some((800.0, 400.0)),
            ..stand("a", 9.0)
        };
        assert!(!following.moved(&resized), "a dock opened");
        assert!(following.next(&view("a", 5.0)).is_some(), "it fits again");
    }

    #[test]
    fn a_step_of_ones_own_ends_the_following() {
        assert!(followed().moved(&stand("b", 0.0)), "another page");
        assert!(followed().moved(&stand("a", 3.0)), "a pan");
        let drawing = Stand {
            in_hand: true,
            ..stand("a", 0.0)
        };
        assert!(followed().moved(&drawing), "an edit under way");
        let edited = Stand {
            steps: [Some(7), None, None, None, None, None],
            ..stand("a", 0.0)
        };
        assert!(followed().moved(&edited), "an edit");

        let mut following = followed();
        following.stands(edited.clone(), None);
        assert!(!following.moved(&edited), "an edit of somebody else");

        let mut following = followed();
        following.settles();
        assert!(!following.moved(&stand("b", 0.0)), "what was open is gone");
        assert!(following.next(&view("a", 0.0)).is_some(), "it shows again");
    }
}
