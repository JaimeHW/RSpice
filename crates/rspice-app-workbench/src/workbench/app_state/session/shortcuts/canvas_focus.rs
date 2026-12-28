//! Whether the engineering canvas holds focus.
//!
//! Shortcut scoping depends on it: the same key means one thing over the
//! canvas and another in a text field.

use egui::{Id, Response};
use rspice_ui_kit::widgets::canvas_entry_closed;

use crate::state::ViewType;
use crate::workbench::state::Workspace;
use crate::workbench::state::open_field::OpenField;

const CANVAS_FOCUS_RECORD_ID: &str = "rspice-engineering-canvas-focus-owner";
const CANVAS_FOCUS_REQUEST_ID: &str = "rspice-engineering-canvas-focus-request";
const CANVAS_FOCUS_RETURN_ID: &str = "rspice-engineering-canvas-focus-return";
const ESCAPE_OWNER_RECORD_ID: &str = "rspice-escape-owner";

/// How many passes a request for canvas focus waits for a canvas to be drawn.
///
/// A route is applied at the end of the pass that asked for it, after the
/// central surface was drawn, and the canvas it lands on is drawn on the
/// next; the margin covers a workspace switch that takes a pass to settle. A
/// request no canvas answers in that time was for a destination that is not a
/// canvas, and is dropped rather than left to take focus from whatever the
/// reader does next.
const CANVAS_FOCUS_REQUEST_PASSES: u64 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CanvasFocusRecord {
    response_id: Id,
    view_type: ViewType,
    /// Which document the canvas drew, by its key.
    view: Id,
}

/// Ask that the next engineering canvas drawn take keyboard focus.
///
/// For a surface that sends the reader to a place on a canvas: the canvas's
/// single-key shortcuts act only while it holds focus, so arriving there
/// without it would leave Delete, W or R doing nothing until the reader
/// clicked the canvas they had just been taken to.
pub fn request_engineering_canvas_focus(ctx: &egui::Context) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|data| data.insert_temp(Id::new(CANVAS_FOCUS_REQUEST_ID), pass));
}

/// Give the keyboard back to the canvas after a toolbar button or a menu row
/// ran a command, unless something else holds it by then.
///
/// Pressing the button took the keyboard from the canvas, and the canvas's
/// single-key shortcuts act only while it holds focus, so a tool chosen on
/// the toolbar was followed by a G or an R that did nothing. A dialog the
/// command opened keeps the field it focused: the return is answered only
/// while no widget holds focus, by a canvas drawn on a later pass within the
/// same margin a request has.
pub fn return_engineering_canvas_focus(ctx: &egui::Context) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|data| data.insert_temp(Id::new(CANVAS_FOCUS_RETURN_ID), pass));
}

/// Report the exact egui response that owns keyboard focus for a schematic,
/// testbench, or symbol canvas drawing the document `view_key` names. Pointer
/// activation explicitly transfers focus from any prior text/control owner to
/// the engineering canvas, and so does a request a surface made by sending the
/// reader here. A document just brought to the front takes the keyboard too,
/// unless a field holds it, so its tool keys act at once, as a drawing editor's
/// do when a view opens.
pub fn report_engineering_canvas_focus(
    response: &Response,
    view_type: Option<ViewType>,
    view_key: &str,
) {
    // A canvas drawn while no open document is the active view has no
    // view whose keys it could take.
    let Some(view_type) = view_type else {
        return;
    };
    let now = response.ctx.cumulative_pass_nr();
    // The canvas drawn in the pass that asked is the one the reader is leaving:
    // the route is applied after it. The request is answered from the next
    // pass on, by whichever canvas the route put in front of the reader.
    let requested = response.ctx.data_mut(|data| {
        let id = Id::new(CANVAS_FOCUS_REQUEST_ID);
        match data.get_temp::<u64>(id) {
            Some(pass) if pass < now => {
                data.remove::<u64>(id);
                now <= pass + CANVAS_FOCUS_REQUEST_PASSES
            }
            Some(_) | None => false,
        }
    });
    let returned = response.ctx.data_mut(|data| {
        let id = Id::new(CANVAS_FOCUS_RETURN_ID);
        match data.get_temp::<u64>(id) {
            Some(pass) if pass < now => {
                data.remove::<u64>(id);
                now <= pass + CANVAS_FOCUS_REQUEST_PASSES
            }
            Some(_) | None => false,
        }
    }) && response.ctx.memory(|memory| memory.focused().is_none())
        || canvas_entry_closed(&response.ctx);
    let view = Id::new(view_key);
    let arrived = response
        .ctx
        .data(|data| data.get_temp::<CanvasFocusRecord>(Id::new(CANVAS_FOCUS_RECORD_ID)))
        .is_none_or(|record| record.view != view || record.view_type != view_type)
        && !response.ctx.text_edit_focused();
    if response.clicked() || response.drag_started() || requested || returned || arrived {
        response.request_focus();
    }
    // Esc drops the canvas's tool, not its keyboard. egui lets go of a
    // focused widget on Escape unless the widget claims the key, and the
    // canvas's single keys act only while it holds focus, so W, R or C after
    // Esc did nothing until the canvas was clicked again. Tab and the arrows
    // are left to egui.
    if response.has_focus() {
        response.ctx.memory_mut(|memory| {
            memory.set_focus_lock_filter(
                response.id,
                egui::EventFilter {
                    escape: true,
                    ..Default::default()
                },
            );
        });
    }
    response.ctx.data_mut(|data| {
        data.insert_temp(
            Id::new(CANVAS_FOCUS_RECORD_ID),
            CanvasFocusRecord {
                response_id: response.id,
                view_type,
                view,
            },
        );
    });
}

/// Record a widget that takes Escape itself while it holds keyboard focus.
///
/// egui lets go of a focused widget on Escape at the start of the pass unless
/// the widget's lock filter claims the key, and a filter is in force only from
/// the second pass the widget holds focus. An Escape on the first pass would
/// then reach the shortcut resolver with nothing focused and resolve to
/// Cancel, although it was meant for the widget; the record is what lets the
/// resolver tell.
pub fn report_escape_owner(response: &Response) {
    if response.has_focus() {
        response.ctx.data_mut(|data| {
            data.insert_temp(Id::new(ESCAPE_OWNER_RECORD_ID), response.id);
        });
    }
}

/// Whether this pass's Escape let go of a widget that takes Escape itself, so
/// the key is that widget's to act on when it is drawn, not a shortcut's.
///
/// Asked before any widget is drawn. Focus held at the end of the last pass
/// and gone at the start of this one was taken by the Escape itself.
pub fn escape_owner_was_let_go(ctx: &egui::Context) -> bool {
    let Some(owner) = ctx.data(|data| data.get_temp::<Id>(Id::new(ESCAPE_OWNER_RECORD_ID))) else {
        return false;
    };
    ctx.input(|input| input.key_pressed(egui::Key::Escape))
        && ctx.memory(|memory| memory.had_focus_last_frame(owner) && memory.focused().is_none())
}

/// Whether this pass's Escape is for something in use on the page: an open
/// list or menu, a field something was typed in, or a widget that takes
/// Escape itself. What holds the page, a drawer or full screen, then leaves
/// the key to it.
///
/// Asked before the page is drawn: a list is closed once it has drawn the
/// key. A widget that uses the key up as it is drawn needs no more than that.
pub fn escape_is_in_use(ctx: &egui::Context, open_field: &OpenField) -> bool {
    ctx.input(|input| input.key_pressed(egui::Key::Escape))
        && (egui::Popup::is_any_open(ctx)
            || rspice_ui_kit::widgets::menu_was_open(ctx)
            || open_field.takes_escape()
            || escape_owner_was_let_go(ctx))
}

pub fn engineering_canvas_has_focus(
    ctx: &egui::Context,
    workspace: Workspace,
    active_view: Option<ViewType>,
) -> bool {
    engineering_canvas(ctx, workspace, active_view)
        .is_some_and(|canvas| ctx.memory(|memory| memory.focused() == Some(canvas)))
}

/// The canvas the document in front draws, if that document is one.
pub fn engineering_canvas(
    ctx: &egui::Context,
    workspace: Workspace,
    active_view: Option<ViewType>,
) -> Option<Id> {
    if workspace != Workspace::Design
        || !matches!(
            active_view,
            Some(ViewType::Schematic | ViewType::Testbench | ViewType::Symbol)
        )
    {
        return None;
    }
    ctx.data(|data| data.get_temp::<CanvasFocusRecord>(Id::new(CANVAS_FOCUS_RECORD_ID)))
        .filter(|record| Some(record.view_type) == active_view)
        .map(|record| record.response_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_ui_kit::raster::HeadlessContext as _;

    #[test]
    fn focus_requires_exact_canvas_id_view_and_workspace() {
        let ctx = egui::Context::default();
        let canvas = Id::new("canvas");
        ctx.data_mut(|data| {
            data.insert_temp(
                Id::new(CANVAS_FOCUS_RECORD_ID),
                CanvasFocusRecord {
                    response_id: canvas,
                    view_type: ViewType::Schematic,
                    view: Id::new("top"),
                },
            );
        });
        ctx.memory_mut(|memory| memory.request_focus(canvas));

        assert!(engineering_canvas_has_focus(
            &ctx,
            Workspace::Design,
            Some(ViewType::Schematic)
        ));
        assert!(!engineering_canvas_has_focus(
            &ctx,
            Workspace::Design,
            Some(ViewType::Symbol)
        ));
        assert!(!engineering_canvas_has_focus(
            &ctx,
            Workspace::Models,
            Some(ViewType::Symbol)
        ));
        assert!(!engineering_canvas_has_focus(
            &ctx,
            Workspace::Results,
            Some(ViewType::Schematic)
        ));

        ctx.memory_mut(|memory| memory.request_focus(Id::new("field")));
        assert!(!engineering_canvas_has_focus(
            &ctx,
            Workspace::Design,
            Some(ViewType::Schematic)
        ));
    }

    /// A request is answered by the canvas drawn on a later pass than the one
    /// that asked — the one drawn in the same pass is the canvas being left —
    /// once, and only while it is fresh.
    #[test]
    fn a_focus_request_is_answered_once_by_the_canvas_the_reader_arrives_at() {
        let ctx = egui::Context::default();
        let canvas = Id::new("canvas");
        let pass = |request: bool, draw: bool| {
            let _ = ctx.run_headless(egui::RawInput::default(), |ui| {
                if request {
                    request_engineering_canvas_focus(ui.ctx());
                }
                if draw {
                    let rect =
                        egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(100.0, 100.0));
                    // accessibility-pointer-shim: test-only stand-in for an
                    // engineering canvas, which publishes its own semantics.
                    let response = ui.interact(rect, canvas, egui::Sense::click());
                    report_engineering_canvas_focus(&response, Some(ViewType::Schematic), "top");
                }
            });
        };
        let focused = || ctx.memory(|memory| memory.focused() == Some(canvas));
        // The view is in front already: arriving at it is not what is tested.
        pass(false, true);
        ctx.memory_mut(|memory| memory.surrender_focus(canvas));

        pass(true, true);
        assert!(
            !focused(),
            "the canvas drawn as the request is made is left"
        );
        pass(false, true);
        assert!(focused(), "the next canvas drawn takes the keyboard");

        ctx.memory_mut(|memory| memory.surrender_focus(canvas));
        pass(false, true);
        assert!(!focused(), "a request is answered once");

        pass(true, false);
        for _ in 1..CANVAS_FOCUS_REQUEST_PASSES {
            pass(false, false);
        }
        pass(false, true);
        assert!(focused(), "a canvas drawn within the margin answers it");

        ctx.memory_mut(|memory| memory.surrender_focus(canvas));
        pass(true, false);
        for _ in 0..CANVAS_FOCUS_REQUEST_PASSES {
            pass(false, false);
        }
        pass(false, true);
        assert!(
            !focused(),
            "a request no canvas answered in time takes nothing from the reader",
        );
    }

    /// After a toolbar button or a menu row, the next canvas drawn takes
    /// the keyboard back, but never from a field that took it first.
    #[test]
    fn a_return_gives_the_canvas_the_keyboard_only_when_nothing_holds_it() {
        let ctx = egui::Context::default();
        let canvas = Id::new("canvas");
        let field = Id::new("field");
        let pass = |give_back: bool| {
            let _ = ctx.run_headless(egui::RawInput::default(), |ui| {
                if give_back {
                    return_engineering_canvas_focus(ui.ctx());
                }
                let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(100.0, 100.0));
                // accessibility-pointer-shim: test-only stand-in for a field
                // beside the canvas; egui keeps focus only on a widget it
                // draws.
                let _ = ui.interact(
                    rect.translate(egui::vec2(200.0, 0.0)),
                    field,
                    egui::Sense::click(),
                );
                // accessibility-pointer-shim: test-only stand-in for an
                // engineering canvas, which publishes its own semantics.
                let response = ui.interact(rect, canvas, egui::Sense::click());
                report_engineering_canvas_focus(&response, Some(ViewType::Symbol), "top");
            });
        };
        let focused = |id| ctx.memory(|memory| memory.focused() == Some(id));
        // The view is in front already: arriving at it is not what is tested.
        pass(false);
        ctx.memory_mut(|memory| memory.surrender_focus(canvas));

        pass(true);
        assert!(!focused(canvas), "the pass the button ran in is left alone");
        pass(false);
        assert!(focused(canvas), "the canvas takes the keyboard back");

        ctx.memory_mut(|memory| memory.request_focus(field));
        pass(true);
        pass(false);
        assert!(focused(field), "a field that holds the keyboard keeps it");
        ctx.memory_mut(|memory| memory.surrender_focus(field));
        pass(false);
        assert!(!focused(canvas), "a return is answered once");
    }
}
