//! The pane's trace list: the control that stands at the right end of every
//! pane's legend row, and the list of every curve of the pane it opens.
//!
//! The control is a part of the legend, not a toolbar button: a hairline box
//! around the count of curves the row does not name, "+11", and the menu
//! chevron, with no fill, in the legend's own lettering. The row's chips run
//! up to one fixed place before it and are cut there whole. The list names
//! every curve, groups a family's members under the family with one tick,
//! and shows, hides and solos them while it stays open.

use std::borrow::Cow;

use egui::Ui;
use rspice_ui_kit::icons::Icon;
use rspice_ui_kit::widgets::{Button, CHECK_BOX_SIDE, CheckState, paint_check_box};
use rspice_ui_kit::{plot::paint_trace_swatch, theme, tokens::Tokens};
use rspice_vocabulary::quantity::QuantityPresentationPolicy;

use super::{
    Coincidence, Entry, LEGEND_SWATCH, Merged, PaneHeaderHost, UnitPaneHeaderResponse, curve_words,
};
use crate::waves::pane::SwatchStyle;
use crate::waves::{ReadoutPolicy, StripModel, StripTrace, cursor_interpolation};

/// A row of the list: the legend chip's height and air above and below it.
const ROW: f32 = 24.0;
/// The indent of a family's member under its family's row: the width of the
/// twist the family's row leads with.
const TWIST: f32 = 16.0;
/// The gap between a row's marks and words.
const GAP: f32 = 6.0;
/// The list's inset from its frame, either side.
const INSET: f32 = 8.0;
/// Room kept between the list's foot and the window's.
const FOOT_ROOM: f32 = 48.0;
/// The narrowest list: a filter field and its two buttons side by side.
const MIN_WIDTH: f32 = 300.0;

/// The height the list may take under a control at `control` before it
/// scrolls: down to the window's foot, less its head and some room, and
/// never fewer than a handful of rows.
pub(super) fn max_height(ctx: &egui::Context, control: egui::Rect) -> f32 {
    /// The list's head above its rows: its words, its bar and its rule.
    const HEAD: f32 = 72.0;
    (ctx.content_rect().bottom() - control.bottom() - HEAD - FOOT_ROOM).max(5.0 * ROW)
}

/// What the pane's control counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Counts {
    /// Every curve of the pane, drawn or hidden.
    pub(super) total: usize,
    /// The curves not drawn.
    pub(super) hidden: usize,
    /// The drawn curves the row has no room to name.
    pub(super) unnamed: usize,
    /// The strip's axes with no room beside its plot.
    pub(super) folded: usize,
}

impl Counts {
    /// The curves the row does not name: those it has no room for and the
    /// hidden ones, which it never names.
    fn off_row(&self) -> usize {
        self.unnamed + self.hidden
    }

    /// The counts in words, for the control's hover and the list's head:
    /// "24 curves · 20 not in the row · 3 hidden".
    pub(super) fn words(&self) -> String {
        let curves = match self.total {
            1 => "1 curve".to_owned(),
            count => format!("{count} curves"),
        };
        let mut words = vec![curves];
        if self.unnamed > 0 {
            words.push(format!("{} not in the row", self.unnamed));
        }
        if self.hidden > 0 {
            words.push(format!("{} hidden", self.hidden));
        }
        match self.folded {
            0 => {}
            1 => words.push("1 axis not drawn".to_owned()),
            count => words.push(format!("{count} axes not drawn")),
        }
        words.join(" \u{b7} ")
    }
}

/// The section's inset to its lettering, either side.
const SECTION_PAD: f32 = 8.0;
/// The menu chevron's side: a kit menu button's.
const CHEVRON: f32 = 11.0;
/// The gap between the figure and the chevron.
const CHEVRON_GAP: f32 = 3.0;

/// The figure the section reads: "+11", or none while the row names every
/// curve.
fn figure(off_row: usize) -> String {
    if off_row == 0 {
        String::new()
    } else {
        format!("+{off_row}")
    }
}

fn figure_galley(ui: &Ui, figure: String) -> std::sync::Arc<egui::Galley> {
    ui.painter().layout_no_wrap(
        figure,
        egui::TextStyle::Button.resolve(ui.style()),
        egui::Color32::PLACEHOLDER,
    )
}

/// The width of a figure `lettering` wide and the chevron after it, none
/// for no figure.
fn lettering_width(lettering: f32) -> f32 {
    if lettering > 0.0 {
        lettering + CHEVRON_GAP + CHEVRON
    } else {
        CHEVRON
    }
}

/// The width the row gives the section: its lettering at the widest figure
/// the pane can come to, every curve off the row, so the chips before it
/// stay put as curves leave and join the row.
pub(super) fn section_width(ui: &Ui, counts: &Counts) -> f32 {
    let widest = figure_galley(ui, figure(counts.total)).size().x;
    SECTION_PAD + lettering_width(widest) + SECTION_PAD
}

/// The section at the row's right end, filling `rect`: the band's height
/// and the pane's right edge, set off from the legend by a rule. Its figure
/// takes the warning ink while an axis has no room beside the plot.
pub(super) fn show_section(
    ui: &mut Ui,
    rect: egui::Rect,
    counts: &Counts,
    name: &str,
) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let c = &t.color;
    let response = ui
        .allocate_rect(rect, egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, name));
    if ui.is_rect_visible(rect) {
        let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&response));
        let lit = open || response.hovered();
        let painter = ui.painter();
        if lit {
            painter.rect_filled(rect, 0.0, c.bg_hover);
        }
        // The rule on the first whole pixel inside the section, where the
        // section's clip keeps all of it.
        let pixel = 1.0 / ui.pixels_per_point();
        let rule = painter.round_to_pixel_center(rect.left() + 0.5 * pixel);
        let rule = if rule < rect.left() {
            rule + pixel
        } else {
            rule
        };
        painter.vline(rule, rect.y_range(), egui::Stroke::new(1.0, c.border));
        let ink = if lit { c.text } else { c.text_dim };
        let figure = figure(counts.off_row());
        let lettered = !figure.is_empty();
        let galley = figure_galley(ui, figure);
        let width = lettering_width(if lettered { galley.size().x } else { 0.0 });
        let mut x = rect.center().x - width * 0.5;
        if lettered {
            let ink = if counts.folded > 0 { c.warn } else { ink };
            let top = rect.center().y - galley.size().y * 0.5;
            let size = galley.size().x;
            painter.galley(egui::pos2(x, top), galley, ink);
            x += size + CHEVRON_GAP;
        }
        let chevron = egui::Rect::from_min_size(
            egui::pos2(x, rect.center().y - CHEVRON * 0.5),
            egui::vec2(CHEVRON, CHEVRON),
        );
        Icon::ChevronDown.paint(painter, chevron, ink);
    }
    theme::paint_focus_ring(ui, &response, rect);
    response
}

/// One curve of the list, as it reads there.
struct Row<'e> {
    entry: &'e Entry<'e>,
    /// The whole name, which the filter reads.
    name: String,
    /// The family it belongs to and its name inside it, `("V(out)",
    /// "temp=27 °C, rload=1k")`.
    family: Option<(String, String)>,
    visible: bool,
    /// The members a coincident family's line stands for besides its own.
    also: &'e [&'e StripTrace],
}

/// A family of the list: its name, and its members by their place among
/// the rows.
struct Family {
    title: String,
    members: Vec<usize>,
}

/// One item at the list's top level, in the list's order.
enum Item {
    Single(usize),
    Family(usize),
}

/// One line the list draws, after its filter and the families folded up.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Line {
    Family(usize),
    Curve { row: usize, member: bool },
}

/// What the list reads every curve against.
pub(super) struct ListInput<'a, 'e> {
    pub(super) model: &'a StripModel,
    /// Every curve of the pane, signals then the strip's expressions, in an
    /// order that does not change as they are shown and hidden.
    pub(super) entries: &'e [Entry<'e>],
    /// Each signal entry's place among the strip's traces, in the entries'
    /// order.
    pub(super) indices: &'e [usize],
    /// The families the plot found coinciding, each one line.
    pub(super) coincidence: &'e Coincidence<'e>,
    pub(super) cursor_a: &'a Option<(f64, ReadoutPolicy, QuantityPresentationPolicy)>,
    pub(super) folded_axes: &'a [String],
    pub(super) counts: Counts,
    /// Where the list keeps its filter, folds and keyboard place.
    pub(super) id: egui::Id,
    /// The height the list may take before it scrolls.
    pub(super) max_height: f32,
}

/// What a press in the list asks.
enum Ask {
    Toggle(usize),
    ToggleFamily(usize),
    Solo(Vec<usize>),
    All(bool),
    Fold(usize),
}

/// Draw the list inside its popup, and carry out what the reader asks of it.
pub(super) fn show_list(
    ui: &mut Ui,
    input: ListInput<'_, '_>,
    display_name: &impl for<'n> Fn(&'n str) -> Cow<'n, str>,
    host: &mut impl PaneHeaderHost,
    output: &mut UnitPaneHeaderResponse,
) {
    let t = Tokens::get(ui.ctx());
    let c = &t.color;
    let rows: Vec<Row<'_>> = input
        .entries
        .iter()
        .enumerate()
        .map(|(at, entry)| {
            let merged = input
                .indices
                .get(at)
                .and_then(|index| input.coincidence.leads.get(index));
            row_of(entry, merged, display_name)
        })
        .collect();
    let (families, items) = arrange(&rows);
    let folded_id = input.id.with("folded");
    let mut folded: Vec<String> = ui
        .data_mut(|data| data.get_temp::<Vec<String>>(folded_id))
        .unwrap_or_default();
    let filter_id = input.id.with("filter");
    let mut filter = ui
        .data_mut(|data| data.get_temp::<String>(filter_id))
        .unwrap_or_default();
    let needle = filter.trim().to_lowercase();
    let lines = lines_of(&rows, &families, &items, &folded, &needle);

    let width = list_width(ui, &rows, input.model, input.cursor_a);
    ui.set_width(width);
    ui.spacing_mut().item_spacing = egui::vec2(GAP, 6.0);
    let mut ask = None;

    // The head: what the pane holds, in words, and the axes with no room.
    ui.add(
        egui::Label::new(egui::RichText::new(input.counts.words()).color(c.text_dim)).truncate(),
    );
    if !input.folded_axes.is_empty() {
        ui.add(
            egui::Label::new(
                egui::RichText::new(format!(
                    "No room beside the plot for {}",
                    input.folded_axes.join(", ")
                ))
                .color(c.text_dim),
            )
            .wrap(),
        );
    }
    // The bar: the filter, then Show all and Hide all at its right end.
    ui.horizontal(|ui| {
        let buttons = Button::new("Show all").compact().measured_width(ui)
            + Button::new("Hide all").compact().measured_width(ui)
            + 2.0 * ui.spacing().item_spacing.x;
        rspice_ui_kit::widgets::search_field(
            ui,
            filter_id.with("field"),
            "Filter the pane's curves",
            "Filter curves",
            (ui.available_width() - buttons).max(80.0),
            &mut filter,
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let hidden = rows.iter().filter(|row| !row.visible).count();
            if Button::new("Hide all")
                .compact()
                .enabled(hidden < rows.len())
                .show(ui)
                .clicked()
            {
                ask = Some(Ask::All(false));
            }
            if Button::new("Show all")
                .compact()
                .enabled(hidden > 0)
                .show(ui)
                .clicked()
            {
                ask = Some(Ask::All(true));
            }
        });
    });
    ui.data_mut(|data| data.insert_temp(filter_id, filter.clone()));

    // The keys: arrows move the reader's place, Space toggles the line
    // there, unless the filter is being typed into.
    let place_id = input.id.with("place");
    let mut place: Option<usize> = ui
        .data_mut(|data| data.get_temp::<usize>(place_id))
        .filter(|place| *place < lines.len());
    let typing = ui.memory(|memory| {
        memory
            .focused()
            .is_some_and(|focused| focused == filter_id.with("field"))
    });
    let (down, up, space) = ui.input_mut(|keys| {
        (
            keys.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
            keys.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
            !typing && keys.consume_key(egui::Modifiers::NONE, egui::Key::Space),
        )
    });
    let moved = down || up;
    if !lines.is_empty() {
        if down {
            place = Some(place.map_or(0, |at| (at + 1).min(lines.len() - 1)));
        }
        if up {
            place = Some(place.map_or(0, |at| at.saturating_sub(1)));
        }
        if space && let Some(at) = place {
            ask = Some(match lines[at] {
                Line::Family(family) => Ask::ToggleFamily(family),
                Line::Curve { row, .. } => Ask::Toggle(row),
            });
        }
    }

    ui.add_space(2.0);
    rule(ui, width);
    // The list is as tall as its lines up to the height it may take, which
    // the popup is held to rather than to its own last size.
    let viewport = (lines.len().max(1) as f32 * ROW).min(input.max_height);
    let mut scroll = egui::ScrollArea::vertical()
        .max_height(input.max_height)
        .min_scrolled_height(viewport)
        .auto_shrink([false, true]);
    if moved && let Some(at) = place {
        // The place is kept in view: the rows are laid out only where they
        // show, so the offset is set from the place's row.
        let offset_id = input.id.with("offset");
        let offset: f32 = ui
            .data_mut(|data| data.get_temp(offset_id))
            .unwrap_or_default();
        let top = at as f32 * ROW;
        let bottom = top + ROW;
        let wanted = if top < offset {
            Some(top)
        } else if bottom > offset + input.max_height {
            Some(bottom - input.max_height)
        } else {
            None
        };
        if let Some(wanted) = wanted {
            scroll = scroll.vertical_scroll_offset(wanted);
        }
    }
    // The rows stand edge to edge, and the scroll area sizes itself from
    // the spacing it is called with.
    ui.spacing_mut().item_spacing.y = 0.0;
    let shown = scroll.show_rows(ui, ROW, lines.len(), |ui, range| {
        for at in range {
            let line = lines[at];
            let response = match line {
                Line::Family(family) => family_line(ui, &families[family], &rows, &folded),
                Line::Curve { row, member } => {
                    curve_line(ui, &rows[row], member, input.model, input.cursor_a)
                }
            };
            if place == Some(at) {
                ui.painter()
                    .rect_filled(response.rect, 0.0, c.bg_hover.gamma_multiply(0.6));
            }
            let solo = |rows: Vec<usize>| Ask::Solo(rows);
            if response.clicked() {
                place = Some(at);
                let alt = ui.input(|keys| keys.modifiers.alt);
                ask = Some(match (line, alt) {
                    (Line::Family(family), true) => solo(families[family].members.clone()),
                    (Line::Family(family), false) => {
                        // A press on the twist folds the family; anywhere
                        // else on its line ticks it.
                        let twist = response.rect.left() + INSET + TWIST;
                        if response
                            .interact_pointer_pos()
                            .is_some_and(|pointer| pointer.x < twist)
                        {
                            Ask::Fold(family)
                        } else {
                            Ask::ToggleFamily(family)
                        }
                    }
                    (Line::Curve { row, .. }, true) => solo(vec![row]),
                    (Line::Curve { row, .. }, false) => Ask::Toggle(row),
                });
            }
            crate::context_menu::context_menu(&response, |ui| {
                let (only, members) = match line {
                    Line::Family(family) => {
                        ("Show only this family", families[family].members.clone())
                    }
                    Line::Curve { row, .. } => ("Show only this", vec![row]),
                };
                if ui.button(only).clicked() {
                    ask = Some(Ask::Solo(members));
                    ui.close();
                }
                ui.separator();
                if ui.button("Show all").clicked() {
                    ask = Some(Ask::All(true));
                    ui.close();
                }
                if ui.button("Hide all").clicked() {
                    ask = Some(Ask::All(false));
                    ui.close();
                }
            });
        }
        if lines.is_empty() {
            ui.add_space(4.0);
            ui.weak("No curve matches");
        }
    });
    ui.data_mut(|data| data.insert_temp(input.id.with("offset"), shown.state.offset.y));
    ui.data_mut(|data| match place {
        Some(place) => {
            data.insert_temp(place_id, place);
        }
        None => {
            data.remove::<usize>(place_id);
        }
    });

    let Some(ask) = ask else {
        return;
    };
    let count = rows.len();
    // What each row is to be; `None` leaves it as it is.
    let wanted: Vec<Option<bool>> = match ask {
        Ask::Toggle(row) => (0..count)
            .map(|at| (at == row).then_some(!rows[row].visible))
            .collect(),
        Ask::ToggleFamily(family) => {
            let members = &families[family].members;
            let on = members.iter().filter(|row| rows[**row].visible).count();
            let set = CheckState::of(on, members.len()).pressed();
            (0..count)
                .map(|at| members.contains(&at).then_some(set))
                .collect()
        }
        Ask::Solo(members) => (0..count).map(|at| Some(members.contains(&at))).collect(),
        Ask::All(visible) => vec![Some(visible); count],
        Ask::Fold(family) => {
            let title = &families[family].title;
            if let Some(at) = folded.iter().position(|held| held == title) {
                folded.remove(at);
            } else {
                folded.push(title.clone());
            }
            ui.data_mut(|data| data.insert_temp(folded_id, folded));
            return;
        }
    };
    for (row, wanted) in rows.iter().zip(wanted) {
        if wanted.is_some_and(|wanted| wanted != row.visible) {
            match row.entry {
                Entry::Signal(trace) => {
                    host.toggle_trace_visibility(trace);
                    for member in row.also {
                        host.toggle_trace_visibility(member);
                    }
                }
                Entry::Expression(expression) => output.toggle_expression.push(expression.slot),
            }
        }
    }
}

/// `entry` as the list reads it; `merged` when it leads a coincident family,
/// which it then names on one line.
fn row_of<'e>(
    entry: &'e Entry<'e>,
    merged: Option<&'e Merged<'e>>,
    display_name: &impl for<'n> Fn(&'n str) -> Cow<'n, str>,
) -> Row<'e> {
    match (entry, merged) {
        (Entry::Signal(trace), Some(merged)) => Row {
            entry,
            name: merged.words.clone(),
            family: None,
            visible: trace.visible,
            also: &merged.also,
        },
        (Entry::Signal(trace), None) => {
            let name = curve_words(&display_name(&trace.name), trace.kind).into_owned();
            let family = super::family_member(trace, &name).map(|(title, quantity, value)| {
                let member = match quantity {
                    Some(quantity) => format!("{quantity} = {value}"),
                    None => value,
                };
                (title, member)
            });
            Row {
                entry,
                name,
                family,
                visible: trace.visible,
                also: &[],
            }
        }
        (Entry::Expression(expression), _) => Row {
            entry,
            name: expression.label.clone(),
            family: None,
            visible: expression.visible,
            also: &[],
        },
    }
}

/// The families among `rows` and the list's top-level items, each family
/// where its first member stands.
fn arrange(rows: &[Row<'_>]) -> (Vec<Family>, Vec<Item>) {
    let mut families: Vec<Family> = Vec::new();
    let mut items = Vec::new();
    for (at, row) in rows.iter().enumerate() {
        let Some((title, _)) = &row.family else {
            items.push(Item::Single(at));
            continue;
        };
        match families.iter().position(|family| family.title == *title) {
            Some(family) => families[family].members.push(at),
            None => {
                items.push(Item::Family(families.len()));
                families.push(Family {
                    title: title.clone(),
                    members: vec![at],
                });
            }
        }
    }
    (families, items)
}

/// The lines the list draws: a family's line, then its members unless it
/// is folded; under a filter, the curves whose name holds it, a family's
/// members all shown when the family's own name holds it.
fn lines_of(
    rows: &[Row<'_>],
    families: &[Family],
    items: &[Item],
    folded: &[String],
    needle: &str,
) -> Vec<Line> {
    let holds = |text: &str| needle.is_empty() || text.to_lowercase().contains(needle);
    let mut lines = Vec::new();
    for item in items {
        match *item {
            Item::Single(row) => {
                if holds(&rows[row].name) {
                    lines.push(Line::Curve { row, member: false });
                }
            }
            Item::Family(family) => {
                let held = &families[family];
                let whole = holds(&held.title);
                let members: Vec<usize> = held
                    .members
                    .iter()
                    .copied()
                    .filter(|row| whole || holds(&rows[*row].name))
                    .collect();
                if members.is_empty() {
                    continue;
                }
                lines.push(Line::Family(family));
                // A filter opens a folded family on what it found.
                if needle.is_empty() && folded.contains(&held.title) {
                    continue;
                }
                lines.extend(
                    members
                        .into_iter()
                        .map(|row| Line::Curve { row, member: true }),
                );
            }
        }
    }
    lines
}

/// What `row` reads at cursor A, when A is placed: the signal's value in
/// its unit, or what the expression's entry gives.
fn value_at_cursor(
    row: &Row<'_>,
    model: &StripModel,
    cursor_a: &Option<(f64, ReadoutPolicy, QuantityPresentationPolicy)>,
) -> Option<String> {
    match row.entry {
        Entry::Signal(trace) => {
            let (x, presentation, policy) = cursor_a.as_ref()?;
            let digits = usize::from(presentation.displayed_significant_digits().get());
            let value = model.trace_value(
                trace,
                *x,
                cursor_interpolation(presentation.cursor_interpolation()),
            );
            Some(model.format_trace_value(trace, value, digits, *policy))
        }
        Entry::Expression(expression) => expression.at_cursor.clone(),
    }
}

/// The list's width: its widest line, a member's indent and its value
/// included, and never narrower than its filter and buttons need.
fn list_width(
    ui: &Ui,
    rows: &[Row<'_>],
    model: &StripModel,
    cursor_a: &Option<(f64, ReadoutPolicy, QuantityPresentationPolicy)>,
) -> f32 {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let measure = |text: &str, font: &egui::FontId| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), font.clone(), egui::Color32::WHITE)
            .size()
            .x
    };
    let mono = theme::chip_mono();
    let marks = TWIST + CHECK_BOX_SIDE + GAP + LEGEND_SWATCH.x + GAP;
    let widest = rows
        .iter()
        .map(|row| {
            let name = row
                .family
                .as_ref()
                .map_or(row.name.as_str(), |(_, member)| member.as_str());
            let indent = if row.family.is_some() { TWIST } else { 0.0 };
            let value = value_at_cursor(row, model, cursor_a)
                .map_or(0.0, |value| 2.0 * GAP + measure(&value, &mono));
            indent + measure(name, &font) + value
        })
        .fold(0.0, f32::max);
    // The scroll bar takes its width from the rows when the list scrolls.
    (2.0 * INSET + marks + widest + ui.spacing().scroll.allocated_width()).max(MIN_WIDTH)
}

/// The rule under the list's head, the list's whole width.
fn rule(ui: &mut Ui, width: f32) {
    let c = Tokens::get(ui.ctx()).color;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 1.0), egui::Sense::hover());
    ui.painter().hline(
        rect.x_range(),
        rect.center().y,
        egui::Stroke::new(1.0, c.border),
    );
}

/// A line of the list, the list's whole width, that answers a press and a
/// right press, under the pointer in the hover tone.
fn line_rect(ui: &mut Ui, label: &str, ticked: CheckState) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::Checkbox,
            true,
            ticked != CheckState::Off,
            label,
        )
    });
    if response.hovered() {
        let c = Tokens::get(ui.ctx()).color;
        ui.painter().rect_filled(rect, 0.0, c.bg_hover);
    }
    theme::paint_focus_ring(ui, &response, rect);
    response
}

/// A family's line: its twist, one tick for all its members, its name and
/// how many of them are drawn.
fn family_line(
    ui: &mut Ui,
    family: &Family,
    rows: &[Row<'_>],
    folded: &[String],
) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let c = &t.color;
    let on = family
        .members
        .iter()
        .filter(|row| rows[**row].visible)
        .count();
    let ticked = CheckState::of(on, family.members.len());
    let response = line_rect(ui, &family.title, ticked);
    let rect = response.rect;
    let painter = ui.painter();
    let mut x = rect.left() + INSET;
    let twist = if folded.contains(&family.title) {
        Icon::ChevronRight
    } else {
        Icon::ChevronDown
    };
    twist.paint(
        painter,
        egui::Rect::from_center_size(
            egui::pos2(x + TWIST * 0.5 - 2.0, rect.center().y),
            egui::Vec2::splat(12.0),
        ),
        c.text_dim,
    );
    x += TWIST;
    paint_check_box(
        painter,
        egui::Rect::from_min_size(
            egui::pos2(x, rect.center().y - CHECK_BOX_SIDE * 0.5),
            egui::Vec2::splat(CHECK_BOX_SIDE),
        ),
        ticked,
        true,
        response.hovered(),
    );
    x += CHECK_BOX_SIDE + GAP;
    let font = egui::TextStyle::Body.resolve(ui.style());
    let count = format!("{on} of {}", family.members.len());
    let count = painter.layout_no_wrap(count, font.clone(), c.text_dim);
    let right = rect.right() - INSET;
    painter.galley(
        egui::pos2(
            right - count.size().x,
            rect.center().y - count.size().y * 0.5,
        ),
        count.clone(),
        c.text_dim,
    );
    let name = painter.layout_no_wrap(family.title.clone(), font, c.text);
    painter
        .with_clip_rect(rect.with_max_x(right - count.size().x - GAP))
        .galley(
            egui::pos2(x, rect.center().y - name.size().y * 0.5),
            name,
            c.text,
        );
    response
}

/// A curve's line: its tick, its swatch as the plot draws it, its name (a
/// family's member by its name inside the family, under the family's line)
/// and its value at cursor A, its unit muted.
fn curve_line(
    ui: &mut Ui,
    row: &Row<'_>,
    member: bool,
    model: &StripModel,
    cursor_a: &Option<(f64, ReadoutPolicy, QuantityPresentationPolicy)>,
) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let c = &t.color;
    let response = line_rect(ui, &row.name, CheckState::from(row.visible));
    let rect = response.rect;
    let painter = ui.painter();
    let mut x = rect.left() + INSET + TWIST + if member { TWIST } else { 0.0 };
    paint_check_box(
        painter,
        egui::Rect::from_min_size(
            egui::pos2(x, rect.center().y - CHECK_BOX_SIDE * 0.5),
            egui::Vec2::splat(CHECK_BOX_SIDE),
        ),
        CheckState::from(row.visible),
        true,
        response.hovered(),
    );
    x += CHECK_BOX_SIDE + GAP;
    let (color, look) = match row.entry {
        Entry::Signal(trace) => (
            trace.color,
            SwatchStyle::of(trace).look(t.color_safe_traces),
        ),
        Entry::Expression(expression) => (
            expression.color,
            expression.swatch.look(t.color_safe_traces),
        ),
    };
    let swatch = egui::Rect::from_min_size(
        egui::pos2(x, rect.center().y - LEGEND_SWATCH.y * 0.5),
        LEGEND_SWATCH,
    );
    // A hidden curve's swatch is the curve's as it would be drawn, faded.
    let ink = if row.visible {
        color
    } else {
        color.gamma_multiply(0.45)
    };
    paint_trace_swatch(painter, swatch, ink, look, c.bg_panel);
    x += LEGEND_SWATCH.x + GAP;
    let font = egui::TextStyle::Body.resolve(ui.style());
    let right = rect.right() - INSET;
    let mut name_right = right;
    if let Some(value) = value_at_cursor(row, model, cursor_a) {
        // The figure in the text's ink, its unit in the dim one.
        let (figure, unit) = match value.rsplit_once(' ') {
            Some((figure, unit))
                if !unit.is_empty() && !unit.chars().any(|c| c.is_ascii_digit()) =>
            {
                (figure.to_owned(), format!(" {unit}"))
            }
            _ => (value.clone(), String::new()),
        };
        let mono = theme::chip_mono();
        let unit = painter.layout_no_wrap(unit, mono.clone(), c.text_dim);
        let figure = painter.layout_no_wrap(figure, mono, c.text);
        let y = rect.center().y - figure.size().y * 0.5;
        painter.galley(
            egui::pos2(right - unit.size().x, y),
            unit.clone(),
            c.text_dim,
        );
        let left = right - unit.size().x - figure.size().x;
        painter.galley(egui::pos2(left, y), figure, c.text);
        name_right = left - 2.0 * GAP;
    }
    let shown = match (&row.family, member) {
        (Some((_, name)), true) => name.as_str(),
        _ => row.name.as_str(),
    };
    let ink = if row.visible { c.text } else { c.text_dim };
    let name = painter.layout_no_wrap(shown.to_owned(), font, ink);
    painter.with_clip_rect(rect.with_max_x(name_right)).galley(
        egui::pos2(x, rect.center().y - name.size().y * 0.5),
        name,
        ink,
    );
    response
}
