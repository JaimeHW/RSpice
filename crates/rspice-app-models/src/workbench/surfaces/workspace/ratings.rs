//! The Ratings filter in the parts' bar: a range for each rating column of
//! the type chosen, and the control that sets them.
//!
//! A range is of a rating's size, as a datasheet search's is: a P-channel
//! part states -100 V, and "Vds from 40 V" finds it. A part that states no
//! such rating is left out while the range is set.

use egui::{Rect, Sense, Ui, UiBuilder, pos2, vec2};

use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::{
    compact_field_refusal, compact_height, condition_panel, name_control, select_width,
};

use super::catalog::{Catalog, DeviceClass, PartRow, Rating, SourceKey, card_number, rating_heads};

/// The panel's width, and where each thing in a row of it starts.
const PANEL_WIDTH: f32 = 260.0;
const ROW_HEIGHT: f32 = 28.0;
const HEAD_LEFT: f32 = 12.0;
const FROM_LEFT: f32 = 72.0;
const TO_LEFT: f32 = 161.0;
const WELL_WIDTH: f32 = 62.0;
const UNIT_LEFT: f32 = 231.0;
/// The air over the first row and under the last.
const PANEL_PAD: f32 = 6.0;

/// The number `text` says, as a card writes one (`4n`, `1meg`, `40V`), or
/// why it says none.
fn number_typed(text: &str) -> Result<f64, String> {
    let text = text.trim();
    rspice_vocabulary::quantity::engineering::parse_engineering_value(text)
        .ok()
        .filter(|value| value.is_finite())
        .ok_or_else(|| format!("\u{201c}{text}\u{201d} is not a number."))
}

/// The ranges the parts' ratings are kept in, as they are typed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RatingRanges(Vec<RatingRange>);

/// A range of one rating: either end may be empty, for any.
#[derive(Debug, Clone, PartialEq)]
struct RatingRange {
    /// A rating that states the column and its unit.
    of: Rating,
    from: String,
    to: String,
}

impl RatingRange {
    /// The sizes the range keeps, smallest first, and none when neither end
    /// holds a number.
    fn sizes(&self) -> Option<(Option<f64>, Option<f64>)> {
        let size = |text: &str| number_typed(text).ok().map(f64::abs);
        match (size(&self.from), size(&self.to)) {
            (None, None) => None,
            (Some(from), Some(to)) => Some((Some(from.min(to)), Some(from.max(to)))),
            ends => Some(ends),
        }
    }

    /// Why an end is no number, when one is not.
    fn refusal(&self) -> Option<String> {
        [&self.from, &self.to]
            .into_iter()
            .filter(|text| !text.trim().is_empty())
            .find_map(|text| number_typed(text).err())
    }

    /// The range in words, `Vds from 40 V`.
    fn said(&self) -> Option<String> {
        let shown = |value| {
            Rating {
                value,
                ..self.of.clone()
            }
            .shown()
        };
        let head = self.of.head;
        Some(match self.sizes()? {
            (Some(from), Some(to)) => {
                let from = card_number(from);
                format!("{head} {from} to {}", shown(to))
            }
            (Some(from), None) => format!("{head} from {}", shown(from)),
            (None, Some(to)) => format!("{head} to {}", shown(to)),
            (None, None) => return None,
        })
    }
}

impl RatingRanges {
    /// Whether a range is set.
    pub(super) fn is_set(&self) -> bool {
        self.0.iter().any(|range| range.sizes().is_some())
    }

    /// What the control says of the ranges that are set.
    fn said(&self) -> Option<String> {
        let said = self.0.iter().filter_map(RatingRange::said);
        let said = said.collect::<Vec<_>>();
        match said.len() {
            0 | 1 => said.into_iter().next(),
            set => Some(format!("{set} ratings")),
        }
    }

    /// Whether a part is in every range set, asked of many.
    pub(super) fn kept(&self) -> impl Fn(&PartRow) -> bool + use<> {
        /// A value typed as it is listed reads back within a rounding of it.
        const ROUNDING: f64 = 1e-9;

        let sizes = self
            .0
            .iter()
            .filter_map(|range| Some((range.of.head, range.sizes()?)))
            .collect::<Vec<_>>();
        move |part| {
            sizes.iter().all(|(head, (from, to))| {
                part.rating(head).is_some_and(|rating| {
                    let size = rating.value.abs();
                    from.is_none_or(|from| size >= from * (1.0 - ROUNDING))
                        && to.is_none_or(|to| size <= to * (1.0 + ROUNDING))
                })
            })
        }
    }

    /// The range of `rating`'s column, none set until now.
    fn of(&mut self, rating: &Rating) -> &mut RatingRange {
        let at = self.0.iter().position(|range| range.of.head == rating.head);
        let at = at.unwrap_or_else(|| {
            self.0.push(RatingRange {
                of: rating.clone(),
                from: String::new(),
                to: String::new(),
            });
            self.0.len() - 1
        });
        &mut self.0[at]
    }
}

/// The rating columns of `class` that some part of `scope` states, by a
/// rating that does.
pub(super) fn stated(
    catalog: &Catalog,
    scope: &SourceKey,
    class: Option<DeviceClass>,
) -> Vec<Rating> {
    rating_heads(class)
        .iter()
        .filter_map(|head| {
            let mut parts = catalog.in_scope(scope);
            parts.find_map(|(_, part)| {
                (Some(part.class) == class)
                    .then(|| part.rating(head).cloned())
                    .flatten()
            })
        })
        .collect()
}

/// How wide the Ratings control stands with no range set: none where the
/// ratings `stated` give it nothing to set a range on.
pub(super) fn ratings_filter_width(ui: &Ui, stated: &[Rating]) -> f32 {
    if stated.is_empty() {
        return 0.0;
    }
    select_width(ui, &["Ratings".to_owned()])
}

/// The Ratings control: for the ratings `stated`, drawn only when there is
/// one to set a range on or a range is set.
pub(super) fn ratings_filter(ui: &mut Ui, stated: &[Rating], ranges: &mut RatingRanges) {
    let mut rows = stated.to_vec();
    let set = ranges.0.iter().filter(|range| range.sizes().is_some());
    for range in set {
        if !rows.iter().any(|rating| rating.head == range.of.head) {
            rows.push(range.of.clone());
        }
    }
    if rows.is_empty() {
        return;
    }
    let said = ranges.said();
    let panel = condition_panel(
        ui,
        "workbench.models.ratings",
        "Ratings",
        said.as_deref(),
        PANEL_WIDTH,
        |ui, opened| {
            ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
            ui.add_space(PANEL_PAD);
            for (row, rating) in rows.iter().enumerate() {
                range_row(ui, ranges.of(rating), opened && row == 0);
            }
            ui.add_space(PANEL_PAD);
        },
    );
    if panel.cleared {
        *ranges = RatingRanges::default();
    }
}

/// One rating's row: its column's name, the two ends and the unit, and what
/// is wrong under them when an end is no number.
fn range_row(ui: &mut Ui, range: &mut RatingRange, take_keyboard: bool) {
    let t = Tokens::get(ui.ctx());
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(vec2(width, ROW_HEIGHT), Sense::hover());
    // The row's words reach a screen reader as its name; each end is a
    // field named for its rating and end.
    let named = format!("{}, in {}", range.of.head, range.of.unit.symbol());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, &named));
    let middle = rect.center().y;
    let refusal = range.refusal();
    let mut row = ui.new_child(UiBuilder::new().max_rect(rect));
    let say = |ui: &Ui, left: f32, align: egui::Align2, text: &str, ink| {
        let font = theme::sans(tokens::FS_1, FontWeight::Regular);
        let at = pos2(rect.left() + left, middle);
        ui.painter().text(at, align, text, font, ink);
    };
    let head = range.of.head;
    let start = egui::Align2::LEFT_CENTER;
    say(&row, HEAD_LEFT, start, head, t.color.text);
    let between = (FROM_LEFT + WELL_WIDTH + TO_LEFT) * 0.5;
    let centre = egui::Align2::CENTER_CENTER;
    say(&row, between, centre, "to", t.color.text_dim);
    say(
        &row,
        UNIT_LEFT,
        start,
        range.of.unit.symbol(),
        t.color.text_dim,
    );
    let height = compact_height(&t.metrics);
    for (left, end, text) in [
        (FROM_LEFT, "from", &mut range.from),
        (TO_LEFT, "to", &mut range.to),
    ] {
        let wrong = !text.trim().is_empty() && number_typed(text).is_err();
        let well = Rect::from_min_size(
            pos2(rect.left() + left, middle - height * 0.5),
            vec2(WELL_WIDTH, height),
        );
        let field = row.put(
            well,
            egui::TextEdit::singleline(text)
                .id(egui::Id::new(("workbench.models.ratings", head, end)))
                .hint_text(egui::RichText::new("any").font(theme::field_mono()))
                .font(theme::field_mono())
                .vertical_align(egui::Align::Center)
                .margin(egui::Margin::symmetric(tokens::FIELD_TEXT_INSET as i8, 0)),
        );
        name_control(&row, &field, &format!("{head} {end}"));
        if wrong {
            row.painter().rect_stroke(
                field.rect,
                t.radius,
                egui::Stroke::new(1.0, t.color.err),
                egui::StrokeKind::Inside,
            );
        }
        if take_keyboard && end == "from" {
            field.request_focus();
        }
    }
    if let Some(refusal) = refusal {
        compact_field_refusal(ui, rect.left() + FROM_LEFT, HEAD_LEFT, &refusal);
    }
}
