//! What is seen of the selected version beside a list: its first sheet, and a
//! few facts under it.

use egui::{Rect, Ui, UiBuilder, Vec2, pos2, vec2};
use rspice_app_publish::preview::{
    GROUND, LARGEST, PIXELS_PER_POINT, Preview, Shows, TextLanguage,
};
use rspice_cloud_client::contract::StoredProjectFilePart;

use super::super::previews::{Look, Previews, Shown};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};
use crate::ui::widgets::DIALOG_BODY_INSET;

/// The narrowest that a list becomes beside a preview.
const LIST: f32 = 430.0;
/// A preview that had to be narrower than this is left out.
const NARROWEST: f32 = 170.0;
/// The rule between the list and the preview.
const RULE: f32 = 1.0;
/// Around a picture.
const MARGIN: Vec2 = vec2(5.5, 6.0);
/// Over and under the facts.
const AIR: f32 = 6.0;
/// How tall a fact is. Nobody presses one, so it is as tall for a finger.
const FACT: f32 = 24.0;
/// Between a label and its value.
const GAP: f32 = 16.0;
/// The most lines that the names of the results take.
const RESULT_LINES: usize = 2;
/// Every label a fact can have, so that the values stay in one column.
const LABELS: [&str; 6] = [
    "Saved on",
    "Versions",
    "Sheets",
    "Results",
    "Netlists",
    "Verilog files",
];

/// The version that is selected, as far as it is shown beside the list.
#[derive(Clone, Copy)]
pub(super) enum Seen<'a> {
    /// It is not in the cloud yet.
    Nothing,
    /// It is in the cloud, with its preview when it has one.
    Version(Option<&'a StoredProjectFilePart>),
}

/// Draw `list`, and `seen` at its right over its whole height, with `facts`
/// that are known without its preview. The list is told where it has to end
/// at least.
pub(super) fn beside<R>(
    ui: &mut Ui,
    facts: &[(&str, &str)],
    previews: &mut Previews,
    seen: Seen<'_>,
    list: impl FnOnce(&mut Ui, f32) -> R,
) -> R {
    let largest = Vec2::from(LARGEST) + 2.0 * MARGIN + vec2(RULE, 0.0);
    let whole = ui.available_rect_before_wrap();
    let width = (whole.width() - LIST).min(largest.x);
    let is_shown = width >= NARROWEST;
    let split = whole.right() - if is_shown { width } else { 0.0 };
    let (left, mut right) = whole.split_left_right_at_x(split);
    let least = match is_shown {
        true => whole.top() + largest.y + facts_height(ui, facts.len()),
        false => whole.top(),
    };
    let top_down = egui::Layout::top_down(egui::Align::Min);
    let listed = ui.scope_builder(UiBuilder::new().max_rect(left).layout(top_down), |ui| {
        list(ui, least)
    });
    if is_shown {
        right.max.y = listed.response.rect.bottom();
        ui.expand_to_include_rect(right);
        let mut ui = ui.new_child(UiBuilder::new().max_rect(right).layout(top_down));
        draw(&mut ui, right, facts, previews, seen);
    }
    listed.inner
}

fn draw(
    ui: &mut Ui,
    mut area: Rect,
    facts: &[(&str, &str)],
    previews: &mut Previews,
    seen: Seen<'_>,
) {
    let color = Tokens::get(ui.ctx()).color;
    let rule = egui::Stroke::new(RULE, color.border);
    (ui.painter()).vline(area.left() + 0.5 * RULE, area.y_range(), rule);
    area.min.x += RULE;
    let split = (area.bottom() - facts_height(ui, facts.len())).max(area.top());
    let (above, below) = area.split_top_bottom_at_y(split);
    ui.painter().rect_filled(above, 0.0, GROUND);
    ui.painter().rect_filled(below, 0.0, color.bg_app);
    (ui.painter()).hline(area.x_range(), split + 0.5 * RULE, rule);

    let look = match seen {
        Seen::Version(Some(part)) => Some(previews.look(ui.ctx(), part)),
        _ => None,
    };
    let shown = match (&look, seen) {
        (Some(Look::Is(shown)), _) => Some(*shown),
        (Some(Look::DidNotCome), _) => {
            say(ui, above, "The preview could not be loaded.");
            None
        }
        (None, Seen::Version(None)) => {
            say(ui, above, "No preview.");
            None
        }
        _ => None,
    };
    if let Some(shown) = shown {
        draw_shown(ui, above.shrink2(MARGIN), shown);
    }
    if matches!(seen, Seen::Nothing) {
        return;
    }
    let mut rows = Facts::new(ui, below.shrink2(vec2(DIALOG_BODY_INSET, AIR)));
    for (label, value) in facts {
        rows.add(ui, label, value);
    }
    if let Some(Look::IsComing | Look::Is(_)) = look {
        preview_facts(ui, &mut rows, shown.map(|shown| &shown.preview));
    }
}

fn font() -> egui::FontId {
    theme::sans(tokens::FS_1, FontWeight::Regular)
}

fn line_height(ui: &Ui) -> f32 {
    ui.fonts_mut(|fonts| fonts.row_height(&font()))
}

/// How tall the facts are, with `others` beside those of the preview. They
/// take the same room whether the preview is there or not.
fn facts_height(ui: &Ui, others: usize) -> f32 {
    (others + 2) as f32 * FACT + (RESULT_LINES - 1) as f32 * line_height(ui) + 2.0 * AIR
}

/// A list of facts that is drawn from its top down.
struct Facts {
    /// What is left of its place.
    place: Rect,
    /// Where the values begin.
    values: f32,
    line: f32,
}

impl Facts {
    fn new(ui: &Ui, place: Rect) -> Self {
        let width = |label: &str| {
            let laid = (ui.painter()).layout_no_wrap(label.to_owned(), font(), GROUND);
            laid.size().x
        };
        let widest = LABELS.into_iter().map(width).fold(0.0, f32::max);
        Self {
            place,
            values: place.left() + widest + GAP,
            line: line_height(ui),
        }
    }

    fn value_width(&self) -> f32 {
        (self.place.right() - self.values).max(1.0)
    }

    /// A fact on one line.
    fn add(&mut self, ui: &mut Ui, label: &str, value: &str) -> egui::Response {
        self.add_lines(ui, label, value, 1)
    }

    fn add_lines(&mut self, ui: &mut Ui, label: &str, value: &str, lines: usize) -> egui::Response {
        let color = Tokens::get(ui.ctx()).color;
        let top = self.place.top() + 0.5 * (FACT - self.line);
        let mut write = |words: &str, color, left: f32, right: f32, lines: usize| {
            let end = pos2(right, top + lines as f32 * self.line);
            let place = Rect::from_min_max(pos2(left, top), end);
            let words = egui::RichText::new(words).font(font()).color(color);
            let words = egui::Label::new(words);
            let words = match lines {
                1 => words.truncate(),
                _ => words.wrap(),
            };
            ui.new_child(UiBuilder::new().max_rect(place)).add(words)
        };
        let (left, right) = (self.place.left(), self.place.right());
        write(label, color.text_dim, left, self.values, 1);
        let value = write(value, color.text, self.values, right, lines);
        self.place.min.y += FACT;
        value
    }
}

fn say(ui: &mut Ui, area: Rect, words: &str) {
    let color = Tokens::get(ui.ctx()).color.text_dim;
    let label = egui::RichText::new(words).font(font()).color(color);
    let middle = egui::Layout::centered_and_justified(egui::Direction::TopDown);
    let place = UiBuilder::new().max_rect(area.shrink(12.0)).layout(middle);
    ui.new_child(place).add(egui::Label::new(label).wrap());
}

fn draw_shown(ui: &Ui, area: Rect, shown: &Shown) {
    if let Shows::Text { start, .. } = &shown.preview.shows {
        draw_text(ui, area.shrink2(vec2(6.0, 4.0)), start);
        return;
    }
    let Some(whole) = shown.pictures.first() else {
        return;
    };
    let size = whole.size_vec2() / PIXELS_PER_POINT;
    let scale = (area.width() / size.x).min(area.height() / size.y).min(1.0);
    let pixels = scale * size.x * ui.pixels_per_point();
    // The smallest that is not enlarged.
    let is_enough = |picture: &&egui::TextureHandle| picture.size_vec2().x > pixels - 1.0;
    let picture = (shown.pictures.iter().rev().find(is_enough)).unwrap_or(whole);
    let place = Rect::from_center_size(area.center(), size * scale);
    let place = egui::emath::GuiRounding::round_to_pixels(place, ui.pixels_per_point());
    let all = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    (ui.painter()).image(picture.id(), place, all, egui::Color32::WHITE);
}

/// Draw as many whole lines and letters as `area` has room for.
fn draw_text(ui: &Ui, area: Rect, text: &str) {
    let font = theme::mono(tokens::FS_0, FontWeight::Regular);
    let color = Tokens::get(ui.ctx()).color.text_dim;
    let (line, letter) =
        ui.fonts_mut(|fonts| (fonts.row_height(&font), fonts.glyph_width(&font, '0')));
    let fit = |room: f32, each: f32| (room / each.max(1.0)).floor().max(0.0) as usize;
    let lines = text.lines().take(fit(area.height(), line));
    for (index, words) in lines.enumerate() {
        let words: String = words.chars().take(fit(area.width(), letter)).collect();
        let at = area.left_top() + vec2(0.0, index as f32 * line);
        (ui.painter()).text(at, egui::Align2::LEFT_TOP, words, font.clone(), color);
    }
}

/// What the preview says of the version. Its values are empty until it is
/// there.
fn preview_facts(ui: &mut Ui, rows: &mut Facts, preview: Option<&Preview>) {
    let (label, count) = match preview.map(|preview| &preview.shows) {
        None => ("Sheets", String::new()),
        Some(Shows::Sheet { sheets, .. }) => ("Sheets", sheets.to_string()),
        Some(Shows::Text {
            language, files, ..
        }) => match language {
            TextLanguage::Netlist => ("Netlists", files.to_string()),
            TextLanguage::Verilog => ("Verilog files", files.to_string()),
        },
    };
    rows.add(ui, label, &count);
    let Some(preview) = preview else {
        rows.add(ui, "Results", "");
        return;
    };
    let names = &preview.results;
    if names.is_empty() {
        rows.add(ui, "Results", "None");
        return;
    }
    let width = rows.value_width();
    let said = shortened(names, |words| {
        let laid = (ui.painter()).layout(words.to_owned(), font(), GROUND, width);
        laid.rows.len() <= RESULT_LINES
    });
    let all = names.join(", ");
    let row = rows.add_lines(ui, "Results", &said, RESULT_LINES);
    if said != all {
        row.on_hover_text(all);
    }
}

/// As many of `names` as `fits`, and how many more there are.
fn shortened(names: &[String], fits: impl Fn(&str) -> bool) -> String {
    let all = names.join(", ");
    if fits(&all) {
        return all;
    }
    let some = |count: usize| {
        let more = names.len() - count;
        format!("{} and {more} more", names[..count].join(", "))
    };
    ((1..names.len()).rev().map(some).find(|words| fits(words))).unwrap_or_else(|| some(1))
}
