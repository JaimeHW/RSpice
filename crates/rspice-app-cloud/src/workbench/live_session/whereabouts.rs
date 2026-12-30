//! What this person is at, as the others in a live session see it.

use rspice_cloud_live::{Activity, Point, View};

use super::OpenProject;

impl OpenProject<'_> {
    /// What this person does with `document`, the one in front.
    #[allow(
        clippy::unused_self,
        reason = "the selection comes from the open project"
    )]
    pub(super) fn activity(&self, document: Option<&str>) -> Activity {
        Activity {
            looks_at: document.map(str::to_owned),
            ..Activity::default()
        }
    }

    /// Where the pointer is on `document`, and which part of it is on screen.
    pub(super) fn place(&self, document: Option<&str>) -> (Option<Point>, Option<View>) {
        #[allow(clippy::cast_possible_truncation, reason = "a pixel more or less")]
        let pointer = document.and_then(|document| {
            self.design.canvas_hover().map(|(x, y)| Point {
                document: document.to_owned(),
                x: x as f32,
                y: y as f32,
            })
        });
        (pointer, None)
    }
}
