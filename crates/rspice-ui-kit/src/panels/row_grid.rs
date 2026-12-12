//! One row grid for a page whose columns stand side by side.
//!
//! A section header, a fact row, a tab strip, a table's head and a legend
//! row are each as tall as their own kind is elsewhere. Side by side, those
//! heights put their rules a few points apart, all the way down the page. In
//! a [`row_grid`] every one of them is one row of the design's row height
//! tall, its rule included, so columns that start on one line keep every
//! rule on one line.

use egui::{Ui, UiBuilder, UiStackInfo};

use crate::tokens::Tokens;

/// The tag a grid's `Ui` carries in the [`egui::UiStack`].
const ROW_GRID_TAG: &str = "rspice.row-grid";

/// Lay `add` out on the row grid, across the space `ui` has left.
pub fn row_grid<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.scope_builder(
        UiBuilder::new().ui_stack_info(UiStackInfo::default().with_tag(ROW_GRID_TAG)),
        add,
    )
    .inner
}

/// How tall a row of the grid around `ui` stands; `None` off a grid, and in
/// a composition laid out for a finger, where each row is as tall as its
/// control needs.
#[must_use]
pub fn grid_row(ui: &Ui) -> Option<f32> {
    let metrics = Tokens::get(ui.ctx()).metrics;
    (!metrics.is_touch()
        && ui
            .stack()
            .iter()
            .any(|node| node.tags().contains(ROW_GRID_TAG)))
    .then_some(metrics.row_h)
}
