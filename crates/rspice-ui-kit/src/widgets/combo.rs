//! egui's combo box, holding its value at the size every field holds one.

use egui::style::StyleModifier;
use egui::{AsIdSalt, FontId, InnerResponse, Ui, WidgetText};

use crate::theme;
use crate::tokens::Tokens;

/// A choice's name with a note after it in the secondary tone, as the
/// Stimulus Library names a source type by its plain name and the keyword
/// its netlist line spells it with: "Sinusoidal SIN". No note leaves the name
/// alone.
#[must_use]
pub fn noted(ui: &Ui, name: &str, note: Option<&str>) -> egui::text::LayoutJob {
    let tokens = Tokens::get(ui.ctx());
    let font = theme::field_sans();
    let mut job = egui::text::LayoutJob::default();
    job.append(
        name,
        0.0,
        egui::TextFormat::simple(font.clone(), tokens.color.text),
    );
    if let Some(note) = note {
        // The space keeps the two words apart for a screen reader; the
        // leading room sets them apart for the eye.
        job.append(
            &format!(" {note}"),
            4.0,
            egui::TextFormat::simple(font, tokens.color.text_dim),
        );
    }
    job
}

/// Widen an open list to what the widest of its `entries` needs: the entry
/// whole, then the room every pane keeps for the scroll bar that floats over
/// its right edge. A list only as wide as its widest entry ran that entry
/// under the bar. egui opens a list too wide for the window's room beside
/// its field leftward from the field's right edge, so the list stays in the
/// window. Call it first in the list.
pub fn fit_list<'a>(ui: &mut Ui, entries: impl IntoIterator<Item = &'a egui::text::LayoutJob>) {
    let widest = entries
        .into_iter()
        .map(|job| ui.fonts_mut(|fonts| fonts.layout_job(job.clone())).size().x)
        .fold(0.0, f32::max);
    let room = widest + 2.0 * ui.spacing().button_padding.x + theme::scroll_thumb_room(ui);
    ui.set_min_width(room.ceil());
}

/// egui's combo box, drawing its value and its list at the field size.
///
/// egui sets a combo box's value and the choices in its list in the button
/// style, a size under the one every field and select holds its value at, so
/// a form that mixed the two read as ragged. An application builds its combo
/// boxes here, and a form reads at one size.
#[must_use = "a combo box is shown with `show_ui`"]
pub struct Combo {
    inner: egui::ComboBox,
    font: FontId,
    width: Option<f32>,
    truncates: bool,
}

impl Combo {
    /// A combo box with no label; its accessible name comes from the row.
    pub fn from_id_salt(id_salt: impl AsIdSalt) -> Self {
        Self {
            inner: egui::ComboBox::from_id_salt(id_salt),
            font: theme::field_sans(),
            width: None,
            truncates: false,
        }
    }

    /// The value shown while the list is closed.
    pub fn selected_text(mut self, text: impl Into<WidgetText>) -> Self {
        self.inner = self.inner.selected_text(text);
        self
    }

    /// The box's minimum width, its value's room included.
    pub fn width(mut self, width: f32) -> Self {
        self.inner = self.inner.width(width);
        self.width = Some(width);
        self
    }

    /// Shorten a value too wide for the box instead of widening it.
    pub fn truncate(mut self) -> Self {
        self.inner = self.inner.truncate();
        self.truncates = true;
        self
    }

    /// When the open list closes.
    pub fn close_behavior(mut self, close_behavior: egui::PopupCloseBehavior) -> Self {
        self.inner = self.inner.close_behavior(close_behavior);
        self
    }

    /// Show the box; `menu_contents` builds the list when it is open.
    pub fn show_ui<R>(
        self,
        ui: &mut Ui,
        menu_contents: impl FnOnce(&mut Ui) -> R,
    ) -> InnerResponse<Option<R>> {
        let Self {
            inner,
            font,
            width,
            truncates,
        } = self;
        let list_font = font.clone();
        let inner = inner
            // A menu's rows: one height, no gap between them.
            .popup_style(StyleModifier::new(move |style| {
                super::menu_style(style);
                style.override_font_id = Some(list_font.clone());
            }))
            // The select's own chevron: egui's filled triangle marked every
            // combo box as the odd control out in a form of selects.
            .icon(|ui, rect, _visuals, _open| {
                super::select::paint_select_chevron(
                    ui.painter(),
                    rect.center(),
                    Tokens::get(ui.ctx()).color.text_dim,
                );
            });
        // The closed value is laid out in `ui`'s style; set the field size on
        // it for this one call and give the caller's style back after, so the
        // box keeps the id it would have had and nothing beside it moves.
        let previous = ui.style().override_font_id.clone();
        ui.style_mut().override_font_id = Some(font);
        // egui shortens a value to the room left in the row, not to the box's
        // width: a box that shortens is given no more room than its width.
        let response = match width.filter(|_| truncates) {
            Some(width) => {
                ui.scope(|ui| {
                    ui.set_max_width(width.min(ui.available_width()));
                    inner.show_ui(ui, menu_contents)
                })
                .inner
            }
            None => inner.show_ui(ui, menu_contents),
        };
        ui.style_mut().override_font_id = previous;
        response
    }
}
