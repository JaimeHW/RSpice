//! The panel body: the one inset and the one vertical rhythm every panel
//! primitive lays itself out on.
//!
//! A panel's content sits in a body that starts [`PANEL_INSET`] in from each
//! edge. Anything placed in it — a property row, a note, a button row, a bare
//! label, a field under a stacked label — starts on the inset because the body
//! put it there, so no caller has to remember to. A section header's band and
//! a row's background still reach the panel's edges: they paint across
//! [`panel_bleed`] rather than across their own allocation.
//!
//! The rhythm is owned the same way. Inside a body a section header leaves
//! [`PANEL_SECTION_GAP`] above itself unless it opens the body or stands
//! right under another header, and nothing below, so a section with no rows
//! is its header's band alone. Rows are [`PANEL_ROW_H`] tall. A row that holds
//! a field keeps [`FORM_ROW_GAP`] clear between its field and the field or the
//! band right above it, and so does any other block right under a header: no
//! control touches another or the band over it. Read-only rows stack with no
//! space between them, the first on its header's band, their words clear of
//! it already. The body closes with one more section gap unless it ends on a
//! header. A band that rules its own edges, a table, sits flush: right under
//! a header its top rule lies on the header's band, and a header right under
//! it leaves none.

use egui::{Rect, Ui, UiBuilder, UiStackInfo, Vec2};

use crate::tokens::FORM_ROW_GAP;

/// Where every element in a panel starts, measured from the panel's left edge,
/// and where it stops short of the right one.
pub const PANEL_INSET: f32 = 10.0;
/// A panel row's height at compact density: a property row, a note's line, a
/// problem's line.
pub const PANEL_ROW_H: f32 = 24.0;
/// Space between one section's last row and the next section's header, and
/// between two blocks of one section's body.
pub const PANEL_SECTION_GAP: f32 = 8.0;

/// A panel row is this much shorter than a standalone control at the same
/// density: its field gives up the padding a free-standing control keeps.
const PANEL_ROW_TRIM: f32 = 4.0;
/// Space between a row's edge and the field set in it, above and below.
pub(crate) const PANEL_FIELD_INSET_Y: f32 = 1.0;

/// The tag a body's `Ui` carries in the [`egui::UiStack`].
const PANEL_BODY_TAG: &str = "rspice.panel-body";

/// What a body records about itself for the primitives placed in it.
#[derive(Debug, Clone, Copy)]
struct PanelBody {
    /// The panel's own horizontal extent: where a band or a row background
    /// reaches.
    outer: egui::Rangef,
}

/// The nearest panel body around `ui`, as its tag and its inner rect.
fn enclosing_body(ui: &Ui) -> Option<(PanelBody, Rect, egui::Id)> {
    ui.stack().iter().find_map(|node| {
        node.tags()
            .get_downcast::<PanelBody>(PANEL_BODY_TAG)
            .map(|body| (*body, node.max_rect, node.id))
    })
}

/// Lay `add` out in a panel body: inset [`PANEL_INSET`] from both edges of the
/// space it is given, with rows stacked on the panel rhythm and every text
/// field and select spanning the body unless a row gives it a column.
///
/// Inside a body already, `add` runs in it as it is: a body never nests.
pub fn panel_body<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    if enclosing_body(ui).is_some() {
        return add(ui);
    }
    let outer = ui.available_rect_before_wrap();
    let inner = Rect::from_x_y_ranges(
        (outer.left() + PANEL_INSET)
            ..=(outer.right() - PANEL_INSET).max(outer.left() + PANEL_INSET),
        outer.y_range(),
    );
    let info = UiStackInfo::default().with_tag_value(
        PANEL_BODY_TAG,
        PanelBody {
            outer: outer.x_range(),
        },
    );
    ui.scope_builder(
        UiBuilder::new()
            .max_rect(inner)
            .layout(egui::Layout::top_down(egui::Align::Min))
            .ui_stack_info(info),
        |ui| {
            ui.set_min_width(inner.width());
            let spacing = ui.spacing_mut();
            spacing.item_spacing.y = 0.0;
            // A field's own width is a guess; the body's is the column.
            // `TextEdit` never takes more than the space it is given, so a
            // field a row lays out beside a label still fits its column.
            spacing.text_edit_width = f32::INFINITY;
            let top = ui.cursor().top();
            let inner = add(ui);
            // A body that ends on a header ends on its band: the gap would
            // read as the empty strip of a section with nothing in it.
            if ui.cursor().top() > top + 0.5 && !under_header(ui) {
                ui.add_space(PANEL_SECTION_GAP);
            }
            let body = ui.stack().id;
            ui.data_mut(|data| {
                data.remove_temp::<f32>(header_bottom_id(body));
                data.remove_temp::<f32>(flush_bottom_id(body));
                data.remove_temp::<f32>(row_bottom_id(body));
            });
            inner
        },
    )
    .inner
}

/// Whether `left` is the left edge of the body around `ui`: the body has
/// already inset whatever starts there.
fn on_body_edge(ui: &Ui, left: f32) -> Option<PanelBody> {
    enclosing_body(ui)
        .filter(|(_, inner, _)| (left - inner.left()).abs() < 0.5)
        .map(|(body, _, _)| body)
}

/// How far in from the space a row is given its text starts: nothing on a
/// panel body's edge, where the body has inset it already, and [`PANEL_INSET`]
/// anywhere else.
///
/// A primitive that paints its own row reads this rather than restating the
/// inset, so it lines up with the rows around it in a body and out of one.
pub fn panel_inset(ui: &Ui) -> f32 {
    if on_body_edge(ui, ui.available_rect_before_wrap().left()).is_some() {
        0.0
    } else {
        PANEL_INSET
    }
}

/// `rect` widened to the panel's edges when it sits on a panel body's inset:
/// where a band, a rule or a row's background is painted, so it reaches the
/// panel's edges while the row's text stays on the inset.
pub fn panel_bleed(ui: &Ui, rect: Rect) -> Rect {
    match on_body_edge(ui, rect.left()) {
        Some(body) => Rect::from_x_y_ranges(
            body.outer.min.min(rect.left())..=body.outer.max.max(rect.right()),
            rect.y_range(),
        ),
        None => rect,
    }
}

/// The rule between two rows of a list in a panel: on the pixel row over
/// `row`, across the panel's full width, as a section header's band reaches.
///
/// A list paints it over every row but its first. Nothing follows the last
/// row: the section's own edge closes the list, and a rule there would be a
/// second edge.
pub fn rule_over_row(ui: &Ui, row: Rect) {
    let border = crate::tokens::Tokens::get(ui.ctx()).color.border;
    ui.painter().hline(
        panel_bleed(ui, row).x_range(),
        row.top() - 0.5,
        egui::Stroke::new(1.0, border),
    );
}

/// How tall one panel row is under the active density: [`PANEL_ROW_H`] when
/// compact, the control height less the field padding a row gives up when
/// relaxed, the whole touch target laid out for a finger, and the grid's row
/// on a [`row_grid`](super::row_grid).
///
/// A surface that lays rows into a grid has to know a row's height before it
/// paints one, to size the band the grid sits in.
pub fn property_row_height(ui: &Ui) -> f32 {
    let metrics = crate::tokens::Tokens::get(ui.ctx()).metrics;
    if let Some(row) = super::grid_row(ui) {
        row
    } else if metrics.is_touch() {
        metrics.ctl_h
    } else {
        PANEL_ROW_H.max(metrics.ctl_h - PANEL_ROW_TRIM)
    }
}

/// Where the last section header in the body around `ui` left the cursor.
fn header_bottom_id(body: egui::Id) -> egui::Id {
    body.with("rspice.panel-body.header-bottom")
}

/// Where the last flush band in the body around `ui` ended.
fn flush_bottom_id(body: egui::Id) -> egui::Id {
    body.with("rspice.panel-body.flush-bottom")
}

/// Where the last one-line row in the body around `ui` ended.
fn row_bottom_id(body: egui::Id) -> egui::Id {
    body.with("rspice.panel-body.row-bottom")
}

/// Space a row that holds a field leaves above itself, in the body around
/// `ui`: right under a header or another row, enough that its field stands
/// [`FORM_ROW_GAP`] clear of the band or the field above, each field standing
/// [`PANEL_FIELD_INSET_Y`] in from its row. Under anything else it leaves
/// none; that block keeps its own space.
pub(crate) fn before_field_row(ui: &mut Ui) {
    let Some((_, _, body)) = enclosing_body(ui) else {
        return;
    };
    let top = ui.cursor().top();
    let ends_at = |id: egui::Id| {
        ui.data(|data| data.get_temp::<f32>(id))
            .is_some_and(|bottom| (top - bottom).abs() < 0.5)
    };
    let (on_header, on_row) = (
        ends_at(header_bottom_id(body)),
        ends_at(row_bottom_id(body)),
    );
    if on_header {
        ui.add_space(FORM_ROW_GAP - PANEL_FIELD_INSET_Y);
    } else if on_row {
        ui.add_space(FORM_ROW_GAP - 2.0 * PANEL_FIELD_INSET_Y);
    }
}

/// Where a one-line row ends, recorded so a field row right under it keeps
/// its gap.
pub(crate) fn after_row(ui: &mut Ui, bottom: f32) {
    if let Some((_, _, body)) = enclosing_body(ui) {
        ui.data_mut(|data| data.insert_temp(row_bottom_id(body), bottom));
    }
}

/// Space a section header leaves above itself: one section gap, unless it is
/// the first thing in its body, stands right under a header whose section
/// has no rows, whose band it then sits on, or stands right under a flush
/// band, on whose closing rule its own rule, drawn on the row over it, then
/// lies, so the two read as one hairline. Outside a body a header leaves
/// none; the surface it sits on owns that space.
pub(super) fn before_header(ui: &mut Ui) {
    if let Some((_, inner, body)) = enclosing_body(ui) {
        let top = ui.cursor().top();
        let flush = ui
            .data(|data| data.get_temp::<f32>(flush_bottom_id(body)))
            .is_some_and(|bottom| (top - bottom).abs() < 0.5);
        if !flush && top > inner.top() + 0.5 && !under_header(ui) {
            ui.add_space(PANEL_SECTION_GAP);
        }
    }
}

/// Whether nothing stands between the cursor and the section header above
/// it, in the body around `ui`.
fn under_header(ui: &Ui) -> bool {
    enclosing_body(ui)
        .and_then(|(_, _, body)| ui.data(|data| data.get_temp::<f32>(header_bottom_id(body))))
        .is_some_and(|bottom| (ui.cursor().top() - bottom).abs() < 0.5)
}

/// Marks the cursor as where a band that rules its own edges ends, so a
/// section header right under it sits on its edge.
pub(crate) fn end_flush_band(ui: &mut Ui) {
    if let Some((_, _, body)) = enclosing_body(ui) {
        let bottom = ui.cursor().top();
        ui.data_mut(|data| data.insert_temp(flush_bottom_id(body), bottom));
    }
}

/// Where a section header ends, recorded so the body's first block can tell
/// that it is first, and the next header that its section has no rows.
pub(super) fn after_header(ui: &mut Ui) {
    let Some((_, _, body)) = enclosing_body(ui) else {
        return;
    };
    let bottom = ui.cursor().top();
    ui.data_mut(|data| data.insert_temp(header_bottom_id(body), bottom));
}

/// One section gap between two blocks of the same section body — a list of
/// rows and the button row under it, say. The block right under a header
/// keeps [`FORM_ROW_GAP`] clear of its band instead, as a field row does.
pub fn section_block_gap(ui: &mut Ui) {
    ui.add_space(if under_header(ui) {
        FORM_ROW_GAP
    } else {
        PANEL_SECTION_GAP
    });
}

/// The rect a field takes in a row: the row's value column, a pixel in from
/// its top and bottom.
pub(crate) fn row_field(value: Rect) -> Rect {
    value.shrink2(Vec2::new(0.0, PANEL_FIELD_INSET_Y))
}
