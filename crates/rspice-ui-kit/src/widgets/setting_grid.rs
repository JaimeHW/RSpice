//! The grid a dialog states its choices on, as Preferences does: one label
//! column, every control from one x, each row as tall as its words or its
//! control with the density's bar padding above and below, and a rule under
//! it from edge to edge. A row's label is in the primary text and its help,
//! where it needs one, in the faint text under it, wrapped to the label
//! column.
//!
//! It sits in a flush dialog body between [`super::band_header`] bands, so a
//! dialog's choices and its section bands share one inset and one rhythm.

use egui::{Rect, Sense, Stroke, Ui, UiBuilder, WidgetInfo, WidgetType, pos2, vec2};

use super::DIALOG_BODY_INSET;
use crate::theme::{self, FontWeight};
use crate::tokens::{self, Tokens};

/// Air between the label column and the controls.
pub const SETTING_GRID_GAP: f32 = 20.0;

/// The widest a select or a segmented control on the grid is drawn, so the
/// controls of one dialog stand at one width however wide it is.
pub const SETTING_CONTROL_WIDTH: f32 = 300.0;

/// Air between a row's label and its help.
const HELP_GAP: f32 = 2.0;

/// The label column of one dialog's grid, as wide as its widest label.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SettingGrid {
    label_width: f32,
}

impl SettingGrid {
    /// A grid whose label column holds the widest of `labels` and is never
    /// narrower than `least`, so a help line has room to wrap in.
    #[must_use]
    pub fn new(ui: &Ui, labels: &[&str], least: f32) -> Self {
        let font = label_font();
        let widest = labels
            .iter()
            .map(|label| {
                ui.painter()
                    .layout_no_wrap((*label).to_owned(), font.clone(), egui::Color32::WHITE)
                    .size()
                    .x
                    .ceil()
            })
            .fold(0.0, f32::max);
        Self {
            label_width: widest.max(least),
        }
    }

    /// Where every control starts, from the body's left edge.
    #[must_use]
    pub fn control_left(&self) -> f32 {
        DIALOG_BODY_INSET + self.label_width + SETTING_GRID_GAP
    }

    /// How wide a select or a segmented control is drawn on this grid in
    /// `ui`: the room the control column has, up to
    /// [`SETTING_CONTROL_WIDTH`].
    #[must_use]
    pub fn control_width(&self, ui: &Ui) -> f32 {
        self.value_width(ui).min(SETTING_CONTROL_WIDTH)
    }

    /// The whole width of the control column in `ui`, for a value that is
    /// words rather than a control.
    #[must_use]
    pub fn value_width(&self, ui: &Ui) -> f32 {
        (ui.available_width() - self.control_left() - DIALOG_BODY_INSET).max(1.0)
    }

    /// One row: `label`, with `help` faint under it, and what `control`
    /// draws from the control column's left edge. The label is centred on a
    /// control's height, and on a value taller than that it stands at its
    /// top. Returns what `control` returned.
    pub fn row<R>(
        &self,
        ui: &mut Ui,
        label: &str,
        help: Option<&str>,
        control: impl FnOnce(&mut Ui) -> R,
    ) -> R {
        let t = Tokens::get(ui.ctx());
        let pad = t.metrics.bar_pad;
        let control_height = t.metrics.ctl_h;
        let width = ui.available_width();
        let top = ui.cursor().top();
        let left = ui.max_rect().left();
        let title = ui
            .painter()
            .layout_no_wrap(label.to_owned(), label_font(), t.color.text);
        let help = help.filter(|help| !help.is_empty()).map(|help| {
            ui.painter().layout(
                help.to_owned(),
                theme::sans(tokens::FS_0, FontWeight::Regular),
                t.color.text_faint,
                self.label_width,
            )
        });
        let copy_height =
            title.size().y + help.as_ref().map_or(0.0, |help| HELP_GAP + help.size().y);
        let line = copy_height.max(control_height);
        let value_rect = Rect::from_min_size(
            pos2(
                left + self.control_left(),
                top + pad + (line - control_height) * 0.5,
            ),
            vec2(self.value_width(ui), f32::INFINITY),
        );
        let mut value = ui.new_child(
            UiBuilder::new()
                .max_rect(value_rect)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        value.spacing_mut().item_spacing = vec2(tokens::SP_3, tokens::SP_2);
        let inner = control(&mut value);
        let drawn = value.min_rect().height().max(control_height);
        let content = line.max(drawn + (line - control_height) * 0.5);
        let (rect, response) =
            ui.allocate_exact_size(vec2(width, content + 2.0 * pad), Sense::hover());
        response.widget_info(|| WidgetInfo::labeled(WidgetType::Label, ui.is_enabled(), label));
        let copy_top = top + pad + (line - copy_height) * 0.5;
        let painter = ui.painter();
        painter.galley(
            pos2(left + DIALOG_BODY_INSET, copy_top),
            title.clone(),
            t.color.text,
        );
        if let Some(help) = help {
            painter.galley(
                pos2(
                    left + DIALOG_BODY_INSET,
                    copy_top + title.size().y + HELP_GAP,
                ),
                help,
                t.color.text_faint,
            );
        }
        painter.hline(
            rect.x_range(),
            rect.bottom() - 0.5,
            Stroke::new(1.0, t.color.border),
        );
        inner
    }
}

/// Words in a grid row's control column, as `job` styles them: from the
/// column's left edge, wrapped to it, and centred on a control's height
/// when they fit on one line. Announced as a label of their own words.
pub fn setting_value(ui: &mut Ui, mut job: egui::text::LayoutJob) -> egui::Response {
    let control_height = Tokens::get(ui.ctx()).metrics.ctl_h;
    let width = ui.available_width().max(1.0);
    job.wrap.max_width = width;
    let galley = ui.painter().layout_job(job);
    let height = galley.size().y.max(control_height);
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let words = galley.text().to_owned();
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Label, ui.is_enabled(), &words));
    let top = rect.top() + (height - galley.size().y) * 0.5;
    ui.painter()
        .galley(pos2(rect.left(), top), galley, egui::Color32::PLACEHOLDER);
    response
}

/// The face of a grid row's label.
fn label_font() -> egui::FontId {
    theme::sans(tokens::FS_1, FontWeight::Regular)
}
