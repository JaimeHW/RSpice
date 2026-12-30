//! The whole window of somebody who is followed, drawn in a window of another
//! size: where they point, what they press, what stands around the page and
//! what they selected.

use std::time::{Duration, Instant};

use egui::{Event, Key, Modifiers, Pos2, Rect, vec2};
use rspice_app_cloud::workbench::live_session::together::Together;
use rspice_app_state::state::ComponentType;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_ui_kit::arranged::{Spot, place};

use super::{LOOK, Room, draw, new_project};
use crate::workbench::RSpiceApp;
use crate::workbench::app::veriloga_flow_tests::User;

/// The windows of Ada and of Max, who follows her.
struct Windows {
    ada: User,
    max: User,
    together: Together,
}

impl Windows {
    fn open() -> Self {
        let mut ada = RSpiceApp::test_instance();
        new_project(&mut ada, "Filter");
        draw(&mut ada, ComponentType::Resistor, 2);
        let Room { ada, max, together } = Room::share(ada, LOOK);
        let (ada, mut max) = (User::new(ada), User::new(max));
        max.size = vec2(1240.0, 780.0);
        max.settle();
        let mut windows = Self { ada, max, together };
        (windows.together).follow(&mut windows.max.app.cloud.live);
        windows
    }

    /// Draw both windows until `done`.
    fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let began = Instant::now();
        while !done(self) {
            assert!(began.elapsed() < Duration::from_secs(20), "never: {what}");
            self.ada.frame(Vec::new());
            self.max.frame(Vec::new());
            (self.together).carry(&self.ada.app.cloud.live, &self.max.app.cloud.live);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(self.max.app.cloud.live.follows(), "after {what}");
    }

    /// Where Max sees the pointer of Ada.
    fn pointer(&self) -> Option<Pos2> {
        let point = self.max.app.cloud.live.their_point()?;
        let spot: Spot = serde_json::from_str(&point.document).ok()?;
        place(&self.max.ctx, &spot, vec2(point.x, point.y))
    }

    fn presses(&self) -> u32 {
        (self.max.app.cloud.live.their_point()).map_or(0, |point| point.presses)
    }

    /// Ada points at `name`, and Max sees her pointer at the same place of it.
    fn points_at(&mut self, name: &str) {
        let share = vec2(0.25, 0.75);
        let on = |rect: Rect| rect.min + share * rect.size();
        self.ada
            .frame(vec![Event::PointerMoved(on(self.ada.expect(name)))]);
        self.until(name, |windows| {
            let there = windows.max.find(name).map(on);
            (windows.pointer().zip(there)).is_some_and(|(at, there)| at.distance(there) < 1.0)
        });
    }
}

#[test]
fn a_follower_sees_where_the_other_points_and_presses_in_the_whole_window() {
    let mut windows = Windows::open();
    // The strip with the workspaces, the toolbar, and a panel on either side.
    for control in ["Models", "Undo (Ctrl+Z)", "Masters", "Setup"] {
        windows.points_at(control);
    }
    let before = windows.presses();
    windows.ada.click("Stimulus Library");
    windows.until("the press and the page it opened", |windows| {
        windows.presses() == before + 1
            && windows.max.app.state.workbench.workspace == Workspace::Stimulus
    });
}

#[test]
fn a_follower_has_the_panels_and_the_selection_of_the_other() {
    let mut windows = Windows::open();
    let resistor = windows.ada.app.state.model.schematic.document().components[0].id;
    let selected = |user: &User| {
        let selection = &user.app.state.model.schematic.session.editor.selection;
        selection.components.contains(&resistor)
    };
    let heading = "R1 Resistor";
    assert!(windows.max.find(heading).is_none());
    (windows.ada.app.state.model.schematic.session.editor)
        .selection
        .components
        .insert(resistor);
    windows.until("the part in the inspector", |windows| {
        windows.max.find(heading).is_some() && windows.max.find("No object selected").is_none()
    });
    assert!(selected(&windows.ada) && !selected(&windows.max));

    let shows = |user: &User| {
        let workbench = &user.app.state.workbench;
        (workbench.navigator_visible, workbench.inspector_visible)
    };
    windows.ada.app.state.workbench.navigator_visible = false;
    windows.until("the navigator closed", |windows| !shows(&windows.max).0);
    windows.ada.app.state.workbench.navigator_visible = true;
    windows.ada.app.state.workbench.inspector_visible = false;
    windows.until("the panels the other way round", |windows| {
        shows(&windows.max) == (true, false)
    });

    // Full screen shows the same larger. Going on by oneself ends it, and the
    // window stays as it is.
    let press = |key: Key| Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    };
    windows.max.frame(vec![press(Key::F11)]);
    assert!(windows.max.app.state.workbench.full_screen_presentation);
    assert!(windows.max.app.cloud.live.follows());
    windows.max.frame(vec![press(Key::ArrowRight)]);
    assert!(!windows.max.app.cloud.live.follows());
    assert_eq!(shows(&windows.max), (true, false));
}
