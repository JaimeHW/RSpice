//! Responsive workbench composition policy.

use super::routing::surface_catalog::{SurfaceArchetype, SurfaceId};
use super::state::{WidthClass, WorkbenchSession};

/// Widest the toolbar's plan chip may grow before its copy is clipped.
///
/// Plan names are user-authored and validated up to 96 characters, so some
/// name always has to be clipped; the question is only where. 190 pt left
/// 137 pt of copy — barely the default name — and the space the chip takes
/// comes out of the context-tool lane, which already scrolls. This is the same
/// ceiling `explicit_label_width` gives the toolbar's other text-bearing
/// controls. The toolbar gives the run controls the room they drew in the
/// frame before; before they have drawn, `trailing_controls_width` reserves
/// exactly this for the chip, since a reservation smaller than the paint width
/// lets the scrolling lane run under it. The layout holds it, as it holds the
/// chip's height, because the toolbar reserves the room before the chip's
/// owner draws in it.
///
/// It is wide enough for what the chip says while a check or a run stands:
/// a finding's row and what is wrong with it, a run's task and its point.
pub const RUN_CONFIG_CHIP_MAX_WIDTH: f32 = 360.0;

/// The context docks a surface keeps beside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SurfaceDocks {
    pub navigator: bool,
    pub inspector: bool,
}

impl SurfaceDocks {
    /// Both docks, as a primary workspace keeps them.
    pub const BOTH: Self = Self {
        navigator: true,
        inspector: true,
    };
    /// Neither dock.
    pub const NONE: Self = Self {
        navigator: false,
        inspector: false,
    };

    /// The docks `surface` keeps: none beside a specialist workspace, which
    /// takes the whole width; otherwise the inspector, and the navigator
    /// unless the surface declares it has none.
    #[must_use]
    pub const fn of(surface: SurfaceId) -> Self {
        if matches!(surface.archetype(), SurfaceArchetype::SpecialistWorkspace) {
            return Self::NONE;
        }
        Self {
            navigator: surface.has_navigator(),
            inspector: surface.has_inspector(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutSpec {
    pub width_class: WidthClass,
    pub compact_shell: bool,
    pub coarse_pointer: bool,
    pub show_status_bar: bool,
    pub show_activity_rail: bool,
    pub show_navigator_dock: bool,
    pub show_inspector_dock: bool,
    pub navigator_uses_drawer: bool,
    pub inspector_uses_drawer: bool,
    pub workspaces_uses_drawer: bool,
    pub has_overlay_drawer: bool,
    pub show_console_strip: bool,
    pub show_console_body: bool,
    pub console_resizable: bool,
    pub show_phone_navigation: bool,
    pub toolbar_labels: bool,
    pub toolbar_tool_limit: Option<usize>,
    pub show_run_config_selector: bool,
    pub navigator_resizable: bool,
    pub inspector_resizable: bool,
    pub title_bar_height: f32,
    pub toolbar_height: f32,
    pub toolbar_control_height: f32,
    pub run_control_height: f32,
    pub document_bar_height: f32,
    pub sheet_strip_height: f32,
    pub status_bar_height: f32,
    pub phone_navigation_height: f32,
    pub navigator_width: f32,
    pub navigator_min_width: f32,
    pub navigator_max_width: f32,
    pub navigator_reset_width: f32,
    pub inspector_width: f32,
    pub inspector_min_width: f32,
    pub inspector_max_width: f32,
    pub inspector_reset_width: f32,
    pub console_min_height: f32,
    pub console_max_height: f32,
    pub console_height: f32,
}

impl LayoutSpec {
    #[cfg(any(test, feature = "test-support"))]
    pub fn resolve(viewport_width: f32, viewport_height: f32, state: &WorkbenchSession) -> Self {
        Self::resolve_with_pointer(viewport_width, viewport_height, false, state)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn resolve_with_pointer(
        viewport_width: f32,
        viewport_height: f32,
        coarse_pointer: bool,
        state: &WorkbenchSession,
    ) -> Self {
        Self::resolve_with_pointer_and_document_strip(
            viewport_width,
            viewport_height,
            coarse_pointer,
            true,
            state,
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn resolve_with_pointer_and_document_strip(
        viewport_width: f32,
        viewport_height: f32,
        coarse_pointer: bool,
        document_strip_visible: bool,
        state: &WorkbenchSession,
    ) -> Self {
        Self::resolve_for_shell(
            viewport_width,
            viewport_height,
            coarse_pointer,
            document_strip_visible,
            false,
            true,
            SurfaceDocks::BOTH,
            state,
        )
    }

    pub fn resolve_for_shell(
        viewport_width: f32,
        viewport_height: f32,
        coarse_pointer: bool,
        document_strip_visible: bool,
        sheet_strip_visible: bool,
        project_open: bool,
        docks: SurfaceDocks,
        state: &WorkbenchSession,
    ) -> Self {
        let width_class = WidthClass::for_width(viewport_width);
        let short_landscape = viewport_width <= 900.0 && viewport_height <= 500.0;
        let compact_shell = width_class.uses_bottom_navigation() || short_landscape;
        let navigator_uses_drawer = project_open && docks.navigator && compact_shell;
        let inspector_uses_drawer = project_open
            && docks.inspector
            && (compact_shell || width_class.inspector_uses_drawer());
        let workspaces_uses_drawer = project_open && (viewport_width <= 560.0 || short_landscape);
        let show_console_body =
            (state.console_visible || state.console_maximized) && !state.focus_mode;
        // Explicit mobile/coarse-pointer landscape gives the constrained
        // canvas the entire remaining height. A fine-pointer desktop/browser
        // window at the same dimensions retains the mockup's 31 px strip.
        let show_console_strip = show_console_body || !short_landscape || !coarse_pointer;
        let touch_console = compact_shell || coarse_pointer;
        let maximized = state.console_maximized && !touch_console;
        let metrics = ChromeMetrics::resolve(viewport_width, short_landscape, coarse_pointer);
        let phone_navigation_height = if compact_shell { 54.0 } else { 0.0 };
        let center_stack_height = (viewport_height
            - metrics.title
            - metrics.toolbar
            - if document_strip_visible {
                metrics.document
            } else {
                0.0
            }
            - if sheet_strip_visible {
                metrics.sheet
            } else {
                0.0
            }
            - metrics.status
            - phone_navigation_height)
            .max(metrics.console_tab);
        let (console_min_height, console_max_height, console_height) = if show_console_body {
            let (minimum, maximum) = console_height_bounds(
                touch_console,
                viewport_height,
                center_stack_height,
                maximized,
            );
            let requested = if maximized {
                maximum
            } else if touch_console {
                // Touch compositions do not expose a splitter. Their expanded
                // sheet therefore always uses the mockup's deterministic
                // viewport-relative height instead of a desktop resize.
                maximum
            } else {
                // The Plot page asks for its own share of the stage.
                state.dock_height(center_stack_height)
            };
            (minimum, maximum, requested.clamp(minimum, maximum))
        } else {
            (
                metrics.console_tab,
                metrics.console_tab,
                metrics.console_tab,
            )
        };

        let (navigator_min_width, navigator_max_width, navigator_reset_width) =
            navigator_width_bounds(width_class);
        let (inspector_min_width, inspector_max_width, inspector_reset_width) =
            inspector_width_bounds(width_class);

        let show_navigator_dock = project_open
            && docks.navigator
            && !navigator_uses_drawer
            && !state.focus_mode
            && state.navigator_visible;
        let show_inspector_dock = project_open
            && docks.inspector
            && !inspector_uses_drawer
            && !state.focus_mode
            && state.inspector_visible;

        Self {
            width_class,
            compact_shell,
            coarse_pointer,
            show_status_bar: metrics.status > 0.0,
            show_activity_rail: !compact_shell,
            show_navigator_dock,
            show_inspector_dock,
            navigator_uses_drawer,
            inspector_uses_drawer,
            workspaces_uses_drawer,
            has_overlay_drawer: navigator_uses_drawer
                || inspector_uses_drawer
                || workspaces_uses_drawer,
            show_console_strip,
            show_console_body,
            console_resizable: show_console_body && !touch_console && !maximized,
            show_phone_navigation: compact_shell,
            // The mockup retains labeled tools above its 820 px compact-shell
            // cutoff; only the compact toolbar projects icons alone.
            toolbar_labels: viewport_width > 820.0 && !short_landscape,
            toolbar_tool_limit: toolbar_tool_limit(viewport_width, viewport_height),
            // The run chip stands wherever the toolbar is a workstation's:
            // it is where the reference PVT is edited, and no page edits it
            // instead, so a window too narrow for both docks keeps it too.
            show_run_config_selector: matches!(width_class, WidthClass::Desktop | WidthClass::Wide)
                && !short_landscape,
            // Every docked projection of a context dock carries its splitter;
            // only drawer and touch projections own an exact width.
            navigator_resizable: matches!(width_class, WidthClass::Desktop | WidthClass::Wide),
            inspector_resizable: matches!(width_class, WidthClass::Desktop | WidthClass::Wide),
            title_bar_height: metrics.title,
            toolbar_height: metrics.toolbar,
            toolbar_control_height: metrics.toolbar_control,
            run_control_height: metrics.run_control,
            document_bar_height: metrics.document,
            sheet_strip_height: metrics.sheet,
            status_bar_height: metrics.status,
            phone_navigation_height: 54.0,
            // A persisted dock width is clamped into the resolved class range
            // at read time and never rewritten, so a width chosen on a wide
            // window survives a spell in a narrower one. Without a resize of
            // its own the Desktop class holds the left column at its reset
            // width; wider windows scale the column with the viewport.
            navigator_width: if state.navigator_width_custom {
                state
                    .navigator_width
                    .clamp(navigator_min_width, navigator_max_width)
            } else if matches!(width_class, WidthClass::Desktop) {
                navigator_reset_width
            } else {
                (viewport_width * 0.18).clamp(220.0, 256.0)
            },
            navigator_min_width,
            navigator_max_width,
            navigator_reset_width,
            inspector_width: if state.inspector_width_custom {
                state
                    .inspector_width
                    .clamp(inspector_min_width, inspector_max_width)
            } else {
                (viewport_width * 0.22).clamp(278.0, 312.0)
            },
            inspector_min_width,
            inspector_max_width,
            inspector_reset_width,
            console_min_height,
            console_max_height,
            console_height,
        }
    }
}

/// How many context tools the toolbar keeps at this viewport, or `None` when
/// it counts none: the width of the toolbar's lane still sets the rest aside
/// behind More tools at every viewport.
pub(crate) fn toolbar_tool_limit(viewport_width: f32, viewport_height: f32) -> Option<usize> {
    let short_landscape = viewport_width <= 900.0 && viewport_height <= 500.0;
    if viewport_width <= 560.0 {
        Some(2)
    } else if short_landscape {
        Some(3)
    } else {
        None
    }
}

/// The document bar's height at a viewport: the band across the top of a
/// workspace's documents. A page whose own bar stands in the document bar's
/// place takes this height, and the dock headers beside it take it, so the
/// three end on one line.
pub fn document_bar_height(viewport_width: f32, viewport_height: f32, coarse_pointer: bool) -> f32 {
    let short_landscape = viewport_width <= 900.0 && viewport_height <= 500.0;
    ChromeMetrics::resolve(viewport_width, short_landscape, coarse_pointer).document
}

#[derive(Debug, Clone, Copy)]
struct ChromeMetrics {
    title: f32,
    toolbar: f32,
    toolbar_control: f32,
    run_control: f32,
    document: f32,
    sheet: f32,
    status: f32,
    console_tab: f32,
}

impl ChromeMetrics {
    pub fn resolve(width: f32, short_landscape: bool, coarse_pointer: bool) -> Self {
        let mut metrics = Self {
            title: 35.0,
            toolbar: 45.0,
            toolbar_control: 29.0,
            run_control: 31.0,
            document: 34.0,
            sheet: 0.0,
            status: 25.0,
            console_tab: rspice_ui_kit::widgets::TAB_STRIP_H,
        };

        if width <= 820.0 {
            metrics.title = 42.0;
            metrics.toolbar = 47.0;
            // The responsive shell keeps its compact row heights, while the
            // later mockup accessibility rule gives every toolbar action a
            // 44 px target at <=820 px even for a fine pointer.
            metrics.toolbar_control = 44.0;
            metrics.run_control = 44.0;
            metrics.document = 36.0;
            metrics.status = 27.0;
        }
        if width <= 560.0 {
            metrics.title = 40.0;
            metrics.toolbar = 46.0;
            metrics.status = 0.0;
        }
        if short_landscape {
            metrics.title = 44.0;
            metrics.toolbar = 48.0;
            // The short-landscape rule changes the chrome rows, but does not
            // redefine tool targets. Fine-pointer 821-900 px windows retain
            // the workstation 29/31 px controls; <=820 px and coarse-pointer
            // rules continue to impose their later 44 px minimums.
            metrics.document = 34.0;
            metrics.status = 0.0;
        }
        if coarse_pointer {
            // Coarse pointers additionally inflate shell tracks that are not
            // covered by the <=820 px responsive target rule.
            metrics.title = 44.0;
            metrics.toolbar = 48.0;
            metrics.toolbar_control = 44.0;
            metrics.run_control = 44.0;
            metrics.document = 44.0;
            metrics.console_tab = 44.0;
            // Tablet compositions retain a touch-sized status row. Phone and
            // short-landscape compositions intentionally hide it.
            if width > 560.0 && width <= 1200.0 && !short_landscape {
                metrics.status = 44.0;
            } else if width <= 560.0 || short_landscape {
                metrics.status = 0.0;
            }
        }

        // The sheet strip is the secondary navigation row beneath the document
        // row: its sheets are page tabs, as tall as every strip of them, so
        // its rule meets the side panel's page tabs beside it. A coarse
        // pointer has no shorter step available: every chrome track it
        // touches is already at the minimum target.
        metrics.sheet = if coarse_pointer {
            metrics.document
        } else {
            rspice_ui_kit::widgets::TAB_STRIP_H
        };
        metrics
    }
}

/// Resize contract for the left dock as `(minimum, maximum, reset)`.
///
/// Hierarchical instance paths and net names are long enough that a fixed
/// column truncates them on an ordinary laptop window, so the Desktop class
/// carries a splitter as well. Its 320 px ceiling keeps the canvas the
/// majority of an 821-1260 px window, and its reset restores the 228 px the
/// class holds without a resize. Wide windows carry the full range.
const fn navigator_width_bounds(width_class: WidthClass) -> (f32, f32, f32) {
    match width_class {
        WidthClass::Wide => (220.0, 440.0, 256.0),
        _ => (220.0, 320.0, 228.0),
    }
}

/// Resize contract for the right dock as `(minimum, maximum, reset)`.
///
/// The 278 px property-column floor holds in every class. Narrower classes
/// take the navigator's 320 px ceiling, since a docked pair plus the activity
/// rail must still leave the canvas the larger share of the window, and reset
/// to the 278 px those classes resolve without a resize.
const fn inspector_width_bounds(width_class: WidthClass) -> (f32, f32, f32) {
    match width_class {
        WidthClass::Wide => (278.0, 440.0, 312.0),
        _ => (278.0, 320.0, 278.0),
    }
}

fn console_height_bounds(
    touch_layout: bool,
    viewport_height: f32,
    center_stack_height: f32,
    maximized: bool,
) -> (f32, f32) {
    if touch_layout {
        // Match the touch composition: 42% of viewport height capped at
        // 260 px, with the short-landscape override of 45% capped at 180 px.
        // Ninety pixels is the mockup's splitter accessibility floor.
        let height = if viewport_height <= 500.0 {
            (viewport_height * 0.45).min(180.0)
        } else {
            (viewport_height * 0.42).min(260.0)
        };
        // Preserve the exact viewport formula even in an exceptionally short
        // host window where the ordinary 90 px splitter floor cannot fit.
        (height.min(90.0), height)
    } else if maximized {
        let available = center_stack_height.max(90.0);
        (available, available)
    } else {
        let maximum = (center_stack_height - 120.0).clamp(90.0, 520.0);
        (90.0, maximum)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_project_shell_removes_context_docks_and_drawers() {
        let spec = LayoutSpec::resolve_for_shell(
            1_440.0,
            900.0,
            false,
            false,
            false,
            false,
            SurfaceDocks::BOTH,
            &WorkbenchSession::default(),
        );

        assert!(spec.show_activity_rail);
        assert!(!spec.show_navigator_dock);
        assert!(!spec.show_inspector_dock);
        assert!(!spec.navigator_uses_drawer);
        assert!(!spec.inspector_uses_drawer);
        assert!(!spec.has_overlay_drawer);
    }

    #[test]
    fn commercial_document_shell_removes_only_context_docks_and_drawers() {
        let spec = LayoutSpec::resolve_for_shell(
            1_440.0,
            900.0,
            false,
            true,
            false,
            true,
            SurfaceDocks::NONE,
            &WorkbenchSession::default(),
        );

        assert!(spec.show_activity_rail);
        assert!(!spec.show_navigator_dock);
        assert!(!spec.show_inspector_dock);
        assert!(!spec.navigator_uses_drawer);
        assert!(!spec.inspector_uses_drawer);
        assert!(!spec.has_overlay_drawer);
        assert!(spec.show_console_strip);
    }

    /// A surface that declares no navigator gets neither the dock nor its
    /// drawer, at any width, and keeps its inspector; one that keeps a
    /// navigator gets both.
    #[test]
    fn a_surface_without_a_navigator_keeps_only_its_inspector() {
        let shell = |width: f32, surface: SurfaceId| {
            LayoutSpec::resolve_for_shell(
                width,
                900.0,
                false,
                true,
                false,
                true,
                SurfaceDocks::of(surface),
                &WorkbenchSession::default(),
            )
        };
        assert!(!SurfaceId::Project.has_navigator());
        let project = shell(1_440.0, SurfaceId::Project);
        assert!(!project.show_navigator_dock);
        assert!(project.show_inspector_dock);
        let design = shell(1_440.0, SurfaceId::Design);
        assert!(design.show_navigator_dock);
        assert!(design.show_inspector_dock);

        let compact = shell(700.0, SurfaceId::Project);
        assert!(!compact.navigator_uses_drawer);
        assert!(compact.inspector_uses_drawer);
        assert!(shell(700.0, SurfaceId::Design).navigator_uses_drawer);
    }

    #[test]
    fn a_wide_dock_width_survives_a_spell_in_a_desktop_window() {
        let mut state = WorkbenchSession::default();
        state.navigator_width = 440.0;
        state.navigator_width_custom = true;
        state.inspector_width = 440.0;
        state.inspector_width_custom = true;

        let wide = LayoutSpec::resolve(1_440.0, 900.0, &state);
        assert_eq!(wide.navigator_width, 440.0);
        assert_eq!(wide.inspector_width, 440.0);

        let desktop = LayoutSpec::resolve(1_000.0, 900.0, &state);
        assert_eq!(desktop.navigator_width, 320.0);
        assert_eq!(desktop.inspector_width, 320.0);
        assert_eq!(state.navigator_width, 440.0);
        assert_eq!(state.inspector_width, 440.0);

        let wide_again = LayoutSpec::resolve(1_440.0, 900.0, &state);
        assert_eq!(wide_again.navigator_width, 440.0);
        assert_eq!(wide_again.inspector_width, 440.0);
    }

    #[test]
    fn explicit_dock_resizes_override_responsive_defaults() {
        let mut state = WorkbenchSession::default();
        state.navigator_width = 340.0;
        state.navigator_width_custom = true;
        state.inspector_width = 390.0;
        state.inspector_width_custom = true;
        let spec = LayoutSpec::resolve(1_280.0, 900.0, &state);

        assert_eq!(spec.navigator_width, 340.0);
        assert_eq!(spec.inspector_width, 390.0);
    }

    #[test]
    fn reset_layout_restores_responsive_docks_and_collapsed_console() {
        let mut state = WorkbenchSession::default();
        state.navigator_width = 340.0;
        state.navigator_width_custom = true;
        state.inspector_width = 390.0;
        state.inspector_width_custom = true;
        state.console_height = 410.0;
        state.console_visible = true;
        state.console_maximized = true;

        state.reset_layout();
        let spec = LayoutSpec::resolve(1_440.0, 900.0, &state);

        assert_eq!(spec.navigator_width, 256.0);
        assert_eq!(spec.inspector_width, 312.0);
        assert!(!state.navigator_width_custom);
        assert!(!state.inspector_width_custom);
        assert!(!spec.show_console_body);
        assert_eq!(spec.console_height, 31.0);
    }

    #[test]
    fn maximized_console_consumes_the_complete_center_stack() {
        let mut state = WorkbenchSession::default();
        state.console_maximized = true;

        let spec = LayoutSpec::resolve(1_440.0, 900.0, &state);
        let expected = 900.0 - 35.0 - 45.0 - 34.0 - 25.0;

        assert_eq!(spec.console_min_height, expected);
        assert_eq!(spec.console_max_height, expected);
        assert_eq!(spec.console_height, expected);
        assert!(!spec.console_resizable);
    }

    #[test]
    fn maximized_console_recovers_hidden_single_document_strip_height() {
        let mut state = WorkbenchSession::default();
        state.console_maximized = true;

        let spec = LayoutSpec::resolve_with_pointer_and_document_strip(
            1_440.0, 900.0, false, false, &state,
        );
        let expected = 900.0 - 35.0 - 45.0 - 25.0;

        assert_eq!(spec.console_min_height, expected);
        assert_eq!(spec.console_max_height, expected);
        assert_eq!(spec.console_height, expected);
        assert!(!spec.console_resizable);
    }

    #[test]
    fn focus_mode_collapses_console_and_removes_context_docks() {
        let mut state = WorkbenchSession::default();
        state.focus_mode = true;
        state.console_visible = true;
        let spec = LayoutSpec::resolve(1728.0, 1117.0, &state);

        assert!(!spec.show_navigator_dock);
        assert!(!spec.show_inspector_dock);
        assert!(!spec.show_console_body);
        assert_eq!(spec.console_height, 31.0);
    }
}
