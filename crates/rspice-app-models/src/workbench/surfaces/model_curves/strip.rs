//! The bias strip: each bias of the chosen bench by name, its value in a
//! well as wide as the value, its unit after it, as Results' instrument bar
//! sets its controls. A value is taken when the reader leaves its well or
//! presses Enter.

use egui::{Rect, RichText, Sense, Ui, UiBuilder, pos2, vec2};
use rspice_simulation::model_curves::{BiasKind, BiasValue, Biases, CurveDevice, Fixture};

use super::BenchOf;
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};

/// The strip's inset from the pane's edges.
const STRIP_INSET: f32 = 8.0;
/// The air between a bias's name and its first well.
const NAME_GAP: f32 = 6.0;
/// The air between a value's well and its unit.
const UNIT_GAP: f32 = 3.0;
/// The air either side of the "to" that joins a range's two wells.
const JOIN_GAP: f32 = 6.0;
/// The air between two biases on a row.
const GROUP_GAP: f32 = 16.0;
/// A well's room beside its value: egui's single-line inset either side and
/// the cursor's width.
const WELL_PAD: f32 = 2.0 * 4.0 + 2.0;
/// The least a well holds: two figures, so an empty well is still a well.
const WELL_LEAST: &str = "00";
/// How many times the strip's middling bias a bias is as wide as when it is
/// set on a row of its own rather than in a column with the others.
const WIDE: f32 = 2.0;

/// The text of every well, and the biases it was filled from.
#[derive(Debug, Clone, Default)]
pub(super) struct Drafts {
    filled_for: Option<BenchOf>,
    filled_from: Option<Biases>,
    temperatures: String,
    wells: Vec<String>,
    /// The well whose text is not a number, and what it says.
    refused: Option<String>,
}

impl Drafts {
    /// Refill every well from `biases`, the model and bench they are for.
    pub(super) fn fill(&mut self, bench: BenchOf, fixture: Fixture, biases: Option<&Biases>) {
        self.filled_for = Some(bench);
        self.filled_from = biases.cloned();
        self.refused = None;
        self.temperatures = biases.map_or_else(String::new, |biases| list(&biases.temperatures));
        self.wells = match biases {
            Some(biases) => biases
                .values
                .iter()
                .flat_map(|value| match value {
                    BiasValue::Value(value) => vec![number(*value)],
                    BiasValue::Range { from, to } => vec![number(*from), number(*to)],
                    BiasValue::Steps(values) => vec![list(values)],
                })
                .collect(),
            None => fixture
                .fields()
                .iter()
                .flat_map(|field| match field.kind {
                    BiasKind::Range { .. } => vec![String::new(), String::new()],
                    BiasKind::Value | BiasKind::Steps => vec![String::new()],
                })
                .collect(),
        };
    }

    /// Type `text` into the well at `index`, as a reader would.
    #[cfg(test)]
    pub(super) fn set_well(&mut self, index: usize, text: &str) {
        self.wells[index] = text.to_owned();
    }

    /// The biases the wells say, or the first well that is not a number.
    pub(super) fn read(&self, fixture: Fixture) -> Result<Biases, String> {
        let temperatures = if fixture.temperature_family() {
            parse_list(&self.temperatures)?
        } else {
            self.filled_from
                .as_ref()
                .map(|biases| biases.temperatures.clone())
                .unwrap_or_else(|| vec![25.0])
        };
        let mut wells = self.wells.iter();
        let mut next = || wells.next().map(String::as_str).unwrap_or_default();
        let values = fixture
            .fields()
            .iter()
            .map(|field| {
                Ok(match field.kind {
                    BiasKind::Value => BiasValue::Value(parse(next())?),
                    BiasKind::Range { .. } => {
                        let from = parse(next())?;
                        BiasValue::Range {
                            from,
                            to: parse(next())?,
                        }
                    }
                    BiasKind::Steps => BiasValue::Steps(parse_list(next())?),
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Biases {
            temperatures,
            values,
        })
    }
}

/// A value as the reader writes it: SPICE's scale letters, four figures.
pub(super) fn number(value: f64) -> String {
    const SCALES: [(f64, &str); 9] = [
        (1.0e12, "t"),
        (1.0e9, "g"),
        (1.0e6, "meg"),
        (1.0e3, "k"),
        (1.0, ""),
        (1.0e-3, "m"),
        (1.0e-6, "u"),
        (1.0e-9, "n"),
        (1.0e-12, "p"),
    ];
    if value == 0.0 || !value.is_finite() {
        return format!("{value}");
    }
    let (scale, letter) = SCALES
        .iter()
        .copied()
        .find(|(scale, _)| value.abs() >= *scale * 0.999_95)
        .unwrap_or((1.0e-15, "f"));
    let mantissa = format!("{:.3}", value / scale);
    let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
    format!("{mantissa}{letter}")
}

fn list(values: &[f64]) -> String {
    values
        .iter()
        .map(|value| number(*value))
        .collect::<Vec<_>>()
        .join(", ")
}

fn parse(text: &str) -> Result<f64, String> {
    let text = text.trim();
    rspice_vocabulary::quantity::engineering::parse_engineering_value(text)
        .ok()
        .filter(|value| value.is_finite())
        .ok_or_else(|| format!("\u{201c}{text}\u{201d} is not a number."))
}

fn parse_list(text: &str) -> Result<Vec<f64>, String> {
    let values = text
        .split([',', ';'])
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(parse)
        .collect::<Result<Vec<_>, _>>()?;
    if values.is_empty() {
        Err("Give at least one value.".to_owned())
    } else {
        Ok(values)
    }
}

fn well_id(well: usize) -> egui::Id {
    egui::Id::new(("workbench.models.curves.bias", well))
}

/// Draw the strip for `fixture`'s biases, as `shown` holds them, each named
/// as `device`'s bench names it. Returns the biases the reader has just set,
/// when they differ from `shown`.
///
/// Each bias is its name, then each value in a well as wide as the value,
/// its unit after it, a range's two joined by "to", in the words and wells
/// Results' instrument bar sets its controls in, every name, value and unit
/// on one baseline. The biases stand on one row where it holds them all, else
/// on a grid of as few rows as hold them, its columns lined up.
pub(super) fn bias_strip(
    ui: &mut Ui,
    drafts: &mut Drafts,
    bench: BenchOf,
    device: CurveDevice,
    fixture: Fixture,
    shown: Option<&Biases>,
) -> Option<Biases> {
    // A well being typed in keeps its text; focus anywhere else, as in the
    // text of the model beside the strip, leaves the wells to follow.
    let editing = drafts.filled_for == Some(bench)
        && ui.ctx().memory(|memory| {
            memory.focused().is_some_and(|focused| {
                (0..=drafts.wells.len()).any(|well| focused == well_id(well))
            })
        });
    if drafts.filled_for != Some(bench) || (!editing && drafts.filled_from.as_ref() != shown) {
        drafts.fill(bench, fixture, shown);
    }
    let t = Tokens::get(ui.ctx());
    // Every bias, its wells by their places among the texts: the
    // temperatures first, where the bench draws a family at several.
    let mut biases = Vec::new();
    let mut texts: Vec<&mut String> = Vec::new();
    if fixture.temperature_family() {
        biases.push(Bias {
            name: "T".into(),
            unit: "\u{b0}C",
            label: "Temperatures".into(),
            wells: 0..1,
        });
        texts.push(&mut drafts.temperatures);
    }
    let mut wells = drafts.wells.iter_mut();
    for field in fixture.fields() {
        let count = match field.kind {
            BiasKind::Range { .. } => 2,
            BiasKind::Value | BiasKind::Steps => 1,
        };
        let first = texts.len();
        texts.extend(wells.by_ref().take(count));
        let name = field.name_for(device);
        biases.push(Bias {
            label: name.clone(),
            name,
            unit: field.unit,
            wells: first..texts.len(),
        });
    }
    if biases.is_empty() {
        return None;
    }

    // Measured before anything is laid out, so the rows are chosen whole.
    let field_font = theme::field_mono();
    let figures = |text: &str| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), field_font.clone(), t.color.text)
            .size()
            .x
    };
    let least = figures(WELL_LEAST);
    let well_widths = texts
        .iter()
        .map(|text| figures(text.as_str()).max(least) + WELL_PAD)
        .collect::<Vec<_>>();
    let to_width = bar_words(ui, "to").size().x;
    let measured = biases
        .iter()
        .map(|bias| {
            let name = bar_words(ui, &bias.name).size().x;
            let unit = bar_words(ui, bias.unit).size().x;
            let wells = bias
                .wells
                .clone()
                .map(|well| well_widths[well] + UNIT_GAP + unit)
                .sum::<f32>()
                + (bias.wells.len().saturating_sub(1)) as f32 * (2.0 * JOIN_GAP + to_width);
            (name, NAME_GAP + wells)
        })
        .collect::<Vec<_>>();
    let room = ui.available_width() - 2.0 * STRIP_INSET;
    let layout = Layout::of(&measured, room);

    let control = crate::ui::widgets::compact_height(&t.metrics);
    // Each row as tall as a bar, the last one's last point the strip's rule.
    let row_h = rspice_ui_kit::widgets::compact_page_bar_height(ui);
    let refusal_rows = usize::from(drafts.refused.is_some());
    let height = (layout.rows + refusal_rows) as f32 * row_h;
    let (rect, strip) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    strip.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Other, ui.is_enabled(), "Bench biases")
    });
    ui.painter().rect_filled(rect, 0.0, t.color.bg_panel);
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        egui::Stroke::new(1.0, t.color.border),
    );
    let mut content = ui.new_child(UiBuilder::new().max_rect(rect));
    content.set_clip_rect(rect.intersect(ui.clip_rect()));
    if shown.is_none() {
        content.disable();
    }
    // A value's baseline in its well: the well centres its line.
    let probe = content
        .painter()
        .layout_no_wrap("0".to_owned(), field_font.clone(), t.color.text);
    let baseline_below_centre = first_baseline(&probe) - probe.size().y * 0.5;
    let mut committed = false;
    for (index, bias) in biases.iter().enumerate() {
        let spot = layout.spots[index];
        let centre = rect.top() + row_h * spot.row as f32 + (row_h - 1.0) * 0.5;
        let baseline = centre + baseline_below_centre;
        let mut x = rect.left() + STRIP_INSET + spot.left;
        let say = |ui: &Ui, x: f32, text: &str| {
            let galley = bar_words(ui, text);
            let width = galley.size().x;
            ui.painter().galley(
                pos2(x, baseline - first_baseline(&galley)),
                galley,
                t.color.text_dim,
            );
            width
        };
        say(&content, x, &bias.name);
        x += spot.name + NAME_GAP;
        for (part, well) in bias.wells.clone().enumerate() {
            if part > 0 {
                x += JOIN_GAP;
                x += say(&content, x, "to") + JOIN_GAP;
            }
            let width = well_widths[well];
            let at = Rect::from_min_size(pos2(x, centre - control * 0.5), vec2(width, control));
            let response = content.put(
                at,
                egui::TextEdit::singleline(&mut *texts[well])
                    .id(well_id(well))
                    .font(field_font.clone())
                    .vertical_align(egui::Align::Center),
            );
            crate::ui::widgets::name_control(&content, &response, &bias.label);
            committed |= taken(&response);
            x += width + UNIT_GAP;
            x += say(&content, x, bias.unit);
        }
    }
    if let Some(refusal) = &drafts.refused {
        let line = Rect::from_min_max(
            pos2(
                rect.left() + STRIP_INSET,
                rect.top() + layout.rows as f32 * row_h,
            ),
            pos2(rect.right() - STRIP_INSET, rect.bottom() - 1.0),
        );
        content.put(
            line,
            egui::Label::new(
                RichText::new(refusal)
                    .font(theme::sans(tokens::FS_1, FontWeight::Regular))
                    .color(t.color.err),
            )
            .truncate(),
        );
    }
    if !committed {
        return None;
    }
    match drafts.read(fixture) {
        Ok(biases) => {
            drafts.refused = None;
            (Some(&biases) != shown).then_some(biases)
        }
        Err(refusal) => {
            drafts.refused = Some(refusal);
            None
        }
    }
}

/// One bias of the strip: its name, its unit, the name its wells are read
/// out by, and its wells, by their places among the strip's texts.
struct Bias<'a> {
    name: std::borrow::Cow<'static, str>,
    unit: &'a str,
    label: std::borrow::Cow<'static, str>,
    wells: std::ops::Range<usize>,
}

/// Where each bias of the strip stands.
struct Layout {
    rows: usize,
    spots: Vec<Spot>,
}

/// A bias's row, where it starts from the strip's inset, and the room its
/// name takes before its wells.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Spot {
    row: usize,
    left: f32,
    name: f32,
}

impl Layout {
    /// The biases measured as `measured` ([`Grid::of`]) on as few rows as
    /// `room` holds them. Biases of a like width share columns, lined up;
    /// one far wider than the strip's middling bias stands on a row of its
    /// own under them, so it does not spread the column it would share and
    /// push the biases after it to the strip's far end.
    fn of(measured: &[(f32, f32)], room: f32) -> Self {
        let whole = |index: usize| measured[index].0 + measured[index].1;
        let all = (0..measured.len()).collect::<Vec<_>>();
        if Grid::of(measured, 1).width() <= room {
            return Self::lined_up(measured, &all, room);
        }
        let mut widths = all.iter().map(|&index| whole(index)).collect::<Vec<_>>();
        widths.sort_by(f32::total_cmp);
        let middling = widths.get(widths.len().saturating_sub(1) / 2).copied();
        let (wide, like): (Vec<usize>, Vec<usize>) = all
            .iter()
            .partition(|&&index| middling.is_some_and(|middling| whole(index) > WIDE * middling));
        let mut layout = Self::lined_up(measured, &like, room);
        for index in wide {
            layout.spots[index] = Spot {
                row: layout.rows,
                left: 0.0,
                name: measured[index].0,
            };
            layout.rows += 1;
        }
        layout
    }

    /// The biases `among` in the fewest rows of lined-up columns `room`
    /// holds, the others left for the caller to place.
    fn lined_up(measured: &[(f32, f32)], among: &[usize], room: f32) -> Self {
        let mut spots = vec![Spot::default(); measured.len()];
        if among.is_empty() {
            return Self { rows: 0, spots };
        }
        let picked = among
            .iter()
            .map(|&index| measured[index])
            .collect::<Vec<_>>();
        let grid = (1..=picked.len())
            .map(|rows| Grid::of(&picked, rows))
            .find(|grid| grid.width() <= room)
            .unwrap_or_else(|| Grid::of(&picked, picked.len()));
        for (at, &index) in among.iter().enumerate() {
            let column = at % grid.columns;
            spots[index] = Spot {
                row: at / grid.columns,
                left: grid.left(column),
                name: grid.names[column],
            };
        }
        Self {
            rows: grid.rows,
            spots,
        }
    }
}

/// The biases laid out on `rows` rows, left to right and then down, each
/// column as wide as its widest name and its widest wells, so the names and
/// the wells of a column line up.
struct Grid {
    rows: usize,
    columns: usize,
    names: Vec<f32>,
    wells: Vec<f32>,
}

impl Grid {
    /// `measured` holds each bias's name width and the width of what follows
    /// its name.
    fn of(measured: &[(f32, f32)], rows: usize) -> Self {
        let columns = measured.len().div_ceil(rows.max(1)).max(1);
        let mut names = vec![0.0_f32; columns];
        let mut wells = vec![0.0_f32; columns];
        for (index, (name, rest)) in measured.iter().enumerate() {
            let column = index % columns;
            names[column] = names[column].max(*name);
            wells[column] = wells[column].max(*rest);
        }
        Self {
            rows: measured.len().div_ceil(columns),
            columns,
            names,
            wells,
        }
    }

    /// Where column `column` starts, from the strip's inset.
    fn left(&self, column: usize) -> f32 {
        (0..column)
            .map(|at| self.names[at] + self.wells[at] + GROUP_GAP)
            .sum()
    }

    fn width(&self) -> f32 {
        self.left(self.columns) - GROUP_GAP
    }
}

/// `text` laid out in the words Results' instrument bar names its controls
/// and their units in (`chrome::bars::bar_label`): sans, the smallest size,
/// the dim ink.
fn bar_words(ui: &Ui, text: &str) -> std::sync::Arc<egui::Galley> {
    ui.painter().layout_no_wrap(
        text.to_owned(),
        theme::sans(tokens::FS_0, FontWeight::Regular),
        Tokens::get(ui.ctx()).color.text_dim,
    )
}

/// Where a laid-out line's baseline sits below the top of its galley.
fn first_baseline(galley: &egui::Galley) -> f32 {
    galley.rows.first().map_or(0.0, |placed| {
        placed.pos.y
            + placed
                .row
                .glyphs
                .first()
                .map_or(placed.row.size.y, |glyph| glyph.pos.y)
    })
}

/// Whether the reader has just finished with a well.
fn taken(response: &egui::Response) -> bool {
    response.lost_focus()
        || (response.has_focus()
            && response
                .ctx
                .input(|input| input.key_pressed(egui::Key::Enter)))
}
