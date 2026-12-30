//! Where a window opens, and where one asked back on screen goes. A window
//! is placed when the host opens it and is then the reader's: only Recover
//! off-screen windows moves one that is open.

use super::ApplicationWindowBounds;

/// How far inside the corner of the main window a window put back on screen
/// stands, and how much further each one after it.
const RECOVERY_INSET: f32 = 32.0;
const RECOVERY_CASCADE: f32 = 28.0;
/// How tall a host's title bar stands over a window's content, near enough.
const TITLE_BAR: f32 = 28.0;
/// The least of a title bar a reader can take hold of.
const TITLE_BAR_GRIP: egui::Vec2 = egui::vec2(64.0, 8.0);

/// The monitors the host has and the main window's frame among them, in
/// screen points, each monitor in its own as the host measures a window
/// that stands on it. The host says nothing of either in a browser, nor of
/// the main window's place under Wayland, which places windows itself.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Screens {
    pub monitors: Vec<egui::Rect>,
    pub main: Option<egui::Rect>,
}

impl Screens {
    /// Whether enough of the title bar of a window `width` wide, its frame's
    /// corner at `corner`, shows on a monitor for the reader to move it by.
    /// With the monitors unknown it is taken to.
    fn show_title_bar(&self, corner: egui::Pos2, width: f32) -> bool {
        let bar = egui::Rect::from_min_size(corner, egui::vec2(width, TITLE_BAR));
        self.monitors.is_empty()
            || self.monitors.iter().any(|monitor| {
                let shown = monitor.intersect(bar);
                shown.width() >= TITLE_BAR_GRIP.x && shown.height() >= TITLE_BAR_GRIP.y
            })
    }

    /// Where a window `width` wide is put back on screen, the `index`th of
    /// those that are: inside the main window's corner, or a monitor's when
    /// the main window's own corner is on none.
    fn way_back(&self, width: f32, index: usize) -> Option<egui::Pos2> {
        let inset = RECOVERY_INSET + RECOVERY_CASCADE * index as f32;
        self.main
            .iter()
            .chain(&self.monitors)
            .map(|frame| frame.min + egui::Vec2::splat(inset))
            .find(|corner| self.show_title_bar(*corner, width))
    }
}

/// How a window opens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Opening {
    /// Its frame's corner; `None` leaves the place to the host.
    pub position: Option<egui::Pos2>,
    /// Its content's size, which is what it goes back to when it opens
    /// maximized.
    pub inner_size: egui::Vec2,
    pub maximized: bool,
}

/// What is asked of a window's place this frame: nothing, for a window that
/// is open and was not asked back, so the reader's own moves and resizes are
/// never fought.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct WindowPlacement {
    /// The host has no such window yet.
    pub opens: Option<Opening>,
    /// The open window was asked back on screen.
    pub moves_to: Option<egui::Pos2>,
}

impl WindowPlacement {
    /// `builder` with the window's place when it opens this frame; one that
    /// is open and was asked back is moved.
    #[must_use]
    pub fn apply(
        self,
        ctx: &egui::Context,
        window: egui::ViewportId,
        mut builder: egui::ViewportBuilder,
    ) -> egui::ViewportBuilder {
        if let Some(to) = self.moves_to {
            ctx.send_viewport_cmd_to(window, egui::ViewportCommand::OuterPosition(to));
        }
        let Some(opens) = self.opens else {
            return builder;
        };
        builder = builder.with_inner_size(opens.inner_size);
        if let Some(position) = opens.position {
            builder = builder.with_position(position);
        }
        if opens.maximized {
            builder = builder.with_maximized(true);
        }
        builder
    }
}

impl ApplicationWindowBounds {
    /// Whether the window stands where its title bar shows on no monitor, as
    /// when the one it stood on is gone. A window on any monitor, right of,
    /// above or left of the main one included, stands where the reader put
    /// it.
    pub fn is_off_screen(&self, screens: &Screens) -> bool {
        self.position
            .is_some_and(|corner| !screens.show_title_bar(corner.into(), self.inner_size[0]))
    }

    /// Where to put the window this frame. `opening` when the host has no
    /// such window yet: it opens where it last stood, at its last size, or
    /// back on screen when that is on no monitor and `keep_on_screen`.
    pub(super) fn placement(
        &mut self,
        opening: bool,
        keep_on_screen: bool,
        screens: &Screens,
        index: usize,
    ) -> WindowPlacement {
        let asked_back = std::mem::take(&mut self.recovery_pending);
        let back = asked_back || (opening && keep_on_screen && self.is_off_screen(screens));
        let way_back = back
            .then(|| screens.way_back(self.inner_size[0], index))
            .flatten();
        if !opening {
            return WindowPlacement {
                opens: None,
                moves_to: way_back,
            };
        }
        WindowPlacement {
            opens: Some(Opening {
                position: way_back.or(self.position.map(egui::Pos2::from)),
                inner_size: self.inner_size.into(),
                maximized: self.maximized,
            }),
            moves_to: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A main monitor, and one right of it.
    const MAIN: egui::Rect =
        egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1_920.0, 1_080.0));
    const SECOND: egui::Rect =
        egui::Rect::from_min_max(egui::pos2(1_920.0, 0.0), egui::pos2(4_480.0, 1_440.0));

    fn screens(monitors: &[egui::Rect]) -> Screens {
        Screens {
            monitors: monitors.to_vec(),
            main: Some(egui::Rect::from_min_size(
                egui::pos2(100.0, 80.0),
                egui::vec2(1_400.0, 900.0),
            )),
        }
    }

    /// What the host reports of a window whose frame's corner is `corner`,
    /// its content `content` under the title bar.
    fn reported(corner: [f32; 2], content: egui::Vec2) -> egui::ViewportInfo {
        let corner = egui::Pos2::from(corner);
        egui::ViewportInfo {
            outer_rect: Some(egui::Rect::from_min_size(
                corner,
                content + egui::vec2(0.0, TITLE_BAR),
            )),
            inner_rect: Some(egui::Rect::from_min_size(
                corner + egui::vec2(0.0, TITLE_BAR),
                content,
            )),
            ..Default::default()
        }
    }

    fn stood(corner: [f32; 2]) -> ApplicationWindowBounds {
        let mut bounds = ApplicationWindowBounds::default();
        bounds.record(&reported(corner, egui::vec2(900.0, 600.0)));
        bounds
    }

    fn opens_at(
        bounds: &mut ApplicationWindowBounds,
        screens: &Screens,
        index: usize,
    ) -> Option<egui::Pos2> {
        let placement = bounds.placement(true, true, screens, index);
        placement.opens.expect("the window opens").position
    }

    /// A window opens where it stood, on whichever monitor, at the size it
    /// was, and nothing is asked of it after that, wherever the reader puts
    /// it.
    #[test]
    fn a_window_is_placed_as_it_opens_and_then_left_to_the_reader() {
        let left = egui::Rect::from_min_max(egui::pos2(-1_920.0, 0.0), egui::pos2(0.0, 1_080.0));
        let above = egui::Rect::from_min_max(egui::pos2(0.0, -1_080.0), egui::pos2(1_920.0, 0.0));
        let screens = screens(&[MAIN, SECOND, left, above]);
        for corner in [[2_200.0, 120.0], [-1_500.0, 80.0], [300.0, -1_000.0]] {
            let mut bounds = stood(corner);
            assert_eq!(
                bounds.placement(true, true, &screens, 0).opens,
                Some(Opening {
                    position: Some(corner.into()),
                    inner_size: egui::vec2(900.0, 600.0),
                    maximized: false,
                })
            );
            bounds.record(&reported([5_000.0, 40.0], egui::vec2(700.0, 500.0)));
            assert_eq!(
                bounds.placement(false, true, &screens, 0),
                WindowPlacement::default(),
                "an open window is not moved, even off the edge"
            );
        }
    }

    /// A window whose monitor is gone opens inside the main window's corner,
    /// each beside the one before it, and one whose title bar still shows
    /// opens where it stood. Asked not to, RSpice leaves them where they are.
    #[test]
    fn a_window_whose_monitor_is_gone_opens_beside_the_main_window() {
        let screens = screens(&[MAIN]);
        assert_eq!(
            opens_at(&mut stood([2_300.0, 140.0]), &screens, 0),
            Some(egui::pos2(132.0, 112.0))
        );
        assert_eq!(
            opens_at(&mut stood([2_300.0, 140.0]), &screens, 1),
            Some(egui::pos2(160.0, 140.0))
        );
        for under in [[1_700.0, 200.0], [-600.0, 200.0]] {
            assert_eq!(
                opens_at(&mut stood(under), &screens, 0),
                Some(under.into()),
                "partly over the edge is still on screen"
            );
        }
        assert_eq!(
            opens_at(&mut stood([300.0, -600.0]), &screens, 0),
            Some(egui::pos2(132.0, 112.0)),
            "its lower part shows, but nothing to move it by"
        );
        let left_there = stood([2_300.0, 140.0]).placement(true, false, &screens, 0);
        assert_eq!(
            left_there.opens.and_then(|opens| opens.position),
            Some(egui::pos2(2_300.0, 140.0))
        );
        assert_eq!(
            opens_at(&mut stood([2_300.0, 140.0]), &Screens::default(), 0),
            Some(egui::pos2(2_300.0, 140.0)),
            "where the monitors are unknown, where it stood"
        );
    }

    /// A window that is open and was asked back is moved once.
    #[test]
    fn a_window_asked_back_is_moved_once() {
        let mut bounds = stood([2_300.0, 140.0]);
        bounds.recovery_pending = true;
        let screens = screens(&[MAIN]);
        assert_eq!(
            bounds.placement(false, true, &screens, 0),
            WindowPlacement {
                opens: None,
                moves_to: Some(egui::pos2(132.0, 112.0)),
            }
        );
        assert_eq!(
            bounds.placement(false, true, &screens, 0),
            WindowPlacement::default()
        );
    }

    /// A maximized window opens maximized, and what it goes back to is the
    /// size it had before; so for one that fills the screen.
    #[test]
    fn a_maximized_window_keeps_the_size_it_goes_back_to() {
        let mut bounds = stood([240.0, 160.0]);
        let mut maximized = reported([-8.0, -8.0], egui::vec2(1_936.0, 1_048.0));
        maximized.maximized = Some(true);
        bounds.record(&maximized);
        let screens = screens(&[MAIN]);
        assert_eq!(
            bounds.placement(true, true, &screens, 0).opens,
            Some(Opening {
                position: Some(egui::pos2(240.0, 160.0)),
                inner_size: egui::vec2(900.0, 600.0),
                maximized: true,
            })
        );

        let mut full_screen = reported([0.0, 0.0], MAIN.size());
        full_screen.maximized = Some(false);
        full_screen.fullscreen = Some(true);
        bounds.record(&full_screen);
        assert_eq!(bounds.inner_size, [900.0, 600.0]);
        assert!(!bounds.maximized);
    }

    /// A minimized window stands nowhere on screen: it keeps the place it
    /// had.
    #[test]
    fn a_minimized_window_keeps_its_place() {
        let mut bounds = stood([2_200.0, 120.0]);
        let kept = bounds;
        let mut minimized = reported([-32_000.0, -32_000.0], egui::vec2(160.0, 28.0));
        minimized.minimized = Some(true);
        bounds.record(&minimized);
        assert_eq!(bounds, kept);
    }
}
