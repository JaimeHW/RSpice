//! A fact whose value is many links, such as the parts that use a model:
//! as many as its row holds, then one link that stands for the rest.

use egui::{Align, Align2, Color32, Layout, Pos2, Rect, Response, Sense, Ui, UiBuilder};
use std::sync::Arc;

use super::{PROPERTY_ROW_GAP, announce_row, elide_text, fact_font, link_over, row_slot};
use crate::tokens::Tokens;
use crate::widgets::Button;

/// Links of a [`fact_row_links_on`] row that share the words after them,
/// such as the parts of one drawing and " in amp".
#[derive(Debug, Clone, Copy)]
pub struct LinkRun<'a> {
    /// How many links there are.
    pub count: usize,
    /// What is said after the last of them, with the space before it.
    pub after: &'a str,
}

/// One fact whose value is links, for [`fact_row_links_on`].
pub struct LinksFact<'a> {
    pub label: &'a str,
    /// The links, in runs parted by middots.
    pub runs: &'a [LinkRun<'a>],
    /// What following the link that stands for the rest does.
    pub rest_action: &'a str,
    /// A button at the row's right end.
    pub end: Option<Button<'a>>,
}

/// What a [`fact_row_links_on`] row drew that its caller answers.
pub struct FactLinks {
    /// The link followed, counted across the runs.
    pub followed: Option<usize>,
    /// The link that stands for the ones the row has no room for.
    pub rest: Option<Response>,
    /// The button at the row's end.
    pub end: Option<Response>,
}

/// One run of links as far as the row shows it.
struct Shown {
    links: Vec<(usize, Arc<egui::Galley>)>,
    after: Arc<egui::Galley>,
}

/// A row of a [`fact_rows_on`](super::fact_rows_on) list whose value is
/// links, parted by commas, on a label column `label_width` wide. `name` is
/// what a link says, by its index across the runs, and `action` what
/// following it does.
///
/// The row is one line however many links there are: where they do not all
/// fit, the line ends in one link more, worded by `rest` from how many are
/// not shown and how many are.
pub fn fact_row_links_on<'a>(
    ui: &mut Ui,
    fact: LinksFact<'_>,
    label_width: f32,
    name: impl Fn(usize) -> &'a str,
    action: impl Fn(usize) -> String,
    rest: impl Fn(usize, usize) -> String,
) -> FactLinks {
    let LinksFact {
        label,
        runs,
        rest_action,
        end,
    } = fact;
    let t = Tokens::get(ui.ctx());
    let (ink, dim) = (t.color.text, t.color.text_dim);
    let font = fact_font();
    let (slot, response) = row_slot(ui, Some(label_width), Sense::hover());
    let words = elide_text(ui, label, &font, slot.label.width());
    ui.painter().with_clip_rect(slot.label).text(
        Pos2::new(slot.label.left(), slot.label.center().y),
        Align2::LEFT_CENTER,
        words,
        font.clone(),
        dim,
    );
    let mut value = slot.value;
    if let Some(end) = &end {
        value.max.x -= end.measured_width(ui) + PROPERTY_ROW_GAP;
    }
    let lay = |ui: &Ui, text: &str, color: Color32| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font.clone(), color)
    };
    let comma = lay(ui, ", ", ink);
    let middot = lay(ui, "  \u{b7}  ", t.color.text_faint);
    let shown = fitted(
        ui,
        value.width(),
        runs,
        &|ui, index| lay(ui, name(index), ink),
        &|ui, after| lay(ui, after, dim),
        &|ui, hidden, shown| lay(ui, &rest(hidden, shown), ink).size().x,
        (comma.size().x, middot.size().x),
    );
    let total = runs.iter().map(|run| run.count).sum::<usize>();
    let drawn = shown.iter().map(|run| run.links.len()).sum::<usize>();

    let mut said = String::new();
    let mut x = value.left();
    let mut put = |ui: &Ui, galley: &Arc<egui::Galley>| {
        let size = galley.size();
        let at = Pos2::new(x, value.center().y - size.y * 0.5);
        ui.painter()
            .with_clip_rect(value)
            .galley(at, Arc::clone(galley), ink);
        said.push_str(galley.text());
        x += size.x;
        Rect::from_min_size(at, size)
    };
    let mut followed = None;
    for (place, run) in shown.iter().enumerate() {
        if place > 0 {
            put(ui, &middot);
        }
        for (place, (index, galley)) in run.links.iter().enumerate() {
            if place > 0 {
                put(ui, &comma);
            }
            let words = put(ui, galley);
            let id = response.id.with(("link", *index));
            if link_over(ui, words, value, id, galley.text(), &action(*index)).clicked() {
                followed = Some(*index);
            }
        }
        put(ui, &run.after);
    }
    let rest = (drawn < total).then(|| {
        if drawn > 0 {
            put(ui, &lay(ui, " ", ink));
        }
        let words = lay(ui, &rest(total - drawn, drawn), ink);
        let at = put(ui, &words);
        let id = response.id.with("rest");
        link_over(ui, at, value, id, words.text(), rest_action)
    });
    announce_row(ui, &response, label, &said);
    let end = end.map(|button| {
        let place = Rect::from_min_max(Pos2::new(value.right(), slot.rect.top()), slot.value.max);
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(place)
                .layout(Layout::right_to_left(Align::Center)),
            |ui| button.show(ui),
        )
        .inner
    });
    slot.close(ui);
    FactLinks {
        followed,
        rest,
        end,
    }
}

/// As many of the links of `runs` as `room` holds with the words after the
/// last run shown and, when some are left out, the words for the rest.
fn fitted(
    ui: &Ui,
    room: f32,
    runs: &[LinkRun<'_>],
    link: &dyn Fn(&Ui, usize) -> Arc<egui::Galley>,
    after: &dyn Fn(&Ui, &str) -> Arc<egui::Galley>,
    rest: &dyn Fn(&Ui, usize, usize) -> f32,
    (comma, middot): (f32, f32),
) -> Vec<Shown> {
    let total = runs.iter().map(|run| run.count).sum::<usize>();
    // The widest the words for the rest are, with the space before them.
    let rest = comma + rest(ui, total, 1);
    let mut shown: Vec<Shown> = Vec::new();
    // How many runs, and links of the last, fit with the words for the rest.
    let mut fits = (0, 0);
    let mut x = 0.0;
    let mut index = 0;
    for run in runs.iter().filter(|run| run.count > 0) {
        if !shown.is_empty() {
            x += middot;
        }
        shown.push(Shown {
            links: Vec::new(),
            after: after(ui, run.after),
        });
        let runs = shown.len();
        let held = shown.last_mut().expect("the run was just added");
        let tail = held.after.size().x;
        for place in 0..run.count {
            let words = link(ui, index);
            x += words.size().x + if place > 0 { comma } else { 0.0 };
            held.links.push((index, words));
            index += 1;
            if x + tail + rest <= room {
                fits = (runs, held.links.len());
            }
            if x + tail > room {
                shown.truncate(fits.0);
                if let Some(last) = shown.last_mut() {
                    last.links.truncate(fits.1);
                }
                return shown;
            }
        }
        x += tail;
    }
    shown
}
