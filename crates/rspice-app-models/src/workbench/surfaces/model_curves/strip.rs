//! The bias strip: a transistor's size, then each bias of the chosen bench by
//! name, its value in a well as wide as the value, its unit after it, as
//! Results' instrument bar sets its controls. A value is taken when the
//! reader leaves its well or presses Enter.

use egui::{Rect, RichText, Sense, Ui, UiBuilder, pos2, vec2};
use rspice_simulation::model_curves::{BiasKind, BiasValue, Biases, CurveDevice, Fixture};

use super::{BenchOf, DeviceSize};
use crate::ui::theme::{self, FontWeight};
use crate::ui::tokens::{self, Tokens};

/// The strip's inset from the pane's edges.
pub(in crate::workbench::surfaces) const STRIP_INSET: f32 = 8.0;
/// The air between a bias's name and its first well.
pub(in crate::workbench::surfaces) const NAME_GAP: f32 = 6.0;
/// The air between a value's well and its unit.
const UNIT_GAP: f32 = 3.0;
/// The air either side of the "to" that joins a range's two wells.
const JOIN_GAP: f32 = 6.0;
/// The air between two biases on a row.
pub(in crate::workbench::surfaces) const GROUP_GAP: f32 = 16.0;
/// The least air between two biases, where a row is short of room.
pub(super) const TIGHT_GAP: f32 = 10.0;
/// A well's room beside its value: egui's single-line inset either side and
/// the cursor's width.
const WELL_PAD: f32 = 2.0 * 4.0 + 2.0;
/// The least a well holds: two figures, so an empty well is still a well.
const WELL_LEAST: &str = "00";
/// How many times the strip's middling bias a bias is as wide as when it is
/// set on a row of its own rather than in a column with the others.
const WIDE: f32 = 2.0;

/// One row of named wells, in the words and wells Results' instrument bar
/// sets its controls in: each quantity is its name, its value in a well as
/// wide as the value and its unit, every one on the same baseline and the
/// same air apart. The bias strip is rows of them, and so are the bar and
/// the bands of the datasheet points beside it.
pub(in crate::workbench::surfaces) struct WellRow<'u> {
    pub(in crate::workbench::surfaces) ui: &'u mut Ui,
    centre: f32,
    baseline: f32,
    /// Where the next thing on the row stands.
    pub(in crate::workbench::surfaces) x: f32,
}

impl<'u> WellRow<'u> {
    /// A row from `left`, its middle at `centre`.
    pub(in crate::workbench::surfaces) fn new(ui: &'u mut Ui, left: f32, centre: f32) -> Self {
        // A value's baseline in its well: the well centres its line.
        let probe = ui.painter().layout_no_wrap(
            "0".to_owned(),
            theme::field_mono(),
            Tokens::get(ui.ctx()).color.text,
        );
        Self {
            baseline: centre + first_baseline(&probe) - probe.size().y * 0.5,
            ui,
            centre,
            x: left,
        }
    }

    /// Words that name no quantity.
    pub(in crate::workbench::surfaces) fn words(&mut self, text: &str) {
        let galley = bar_words(self.ui, text);
        let width = galley.size().x;
        self.ui.painter().galley(
            pos2(self.x, self.baseline - first_baseline(&galley)),
            galley,
            Tokens::get(self.ui.ctx()).color.text_dim,
        );
        self.x += width;
    }

    /// The name a quantity starts with.
    pub(in crate::workbench::surfaces) fn name(&mut self, name: &str) {
        self.words(name);
        self.x += NAME_GAP;
    }

    /// What the last well's value is in.
    pub(in crate::workbench::surfaces) fn unit(&mut self, unit: &str) {
        self.x += UNIT_GAP;
        self.words(unit);
    }

    /// Room `width` wide for a control, the row's controls' height tall.
    pub(in crate::workbench::surfaces) fn room(&mut self, width: f32) -> Rect {
        let height = crate::ui::widgets::compact_height(&Tokens::get(self.ui.ctx()).metrics);
        let room = Rect::from_min_size(
            pos2(self.x, self.centre - height * 0.5),
            vec2(width, height),
        );
        self.x += width;
        room
    }

    /// A value's well, read out as `label`, its text in the error tone where
    /// it is `refused`.
    pub(in crate::workbench::surfaces) fn well(
        &mut self,
        id: egui::Id,
        text: &mut String,
        label: &str,
        refused: bool,
    ) -> egui::Response {
        let room = self.room(well_width(self.ui, text));
        let mut well = egui::TextEdit::singleline(text)
            .id(id)
            .font(theme::field_mono())
            .vertical_align(egui::Align::Center);
        if refused {
            well = well.text_color(Tokens::get(self.ui.ctx()).color.err);
        }
        let response = self.ui.put(room, well);
        crate::ui::widgets::name_control(self.ui, &response, label);
        response
    }
}

/// How far a [`WellRow`] runs, measured without drawing it: the row's own
/// steps, for a page that sizes itself to the row before drawing it.
pub(in crate::workbench::surfaces) struct RowSpan<'u> {
    ui: &'u Ui,
    /// Where the next thing on the row would stand.
    pub(in crate::workbench::surfaces) x: f32,
}

impl<'u> RowSpan<'u> {
    /// A row from `left`.
    pub(in crate::workbench::surfaces) const fn new(ui: &'u Ui, left: f32) -> Self {
        Self { ui, x: left }
    }

    /// As [`WellRow::words`].
    pub(in crate::workbench::surfaces) fn words(&mut self, text: &str) {
        self.x += bar_words(self.ui, text).size().x;
    }

    /// As [`WellRow::name`].
    pub(in crate::workbench::surfaces) fn name(&mut self, name: &str) {
        self.words(name);
        self.x += NAME_GAP;
    }

    /// As [`WellRow::unit`].
    pub(in crate::workbench::surfaces) fn unit(&mut self, unit: &str) {
        self.x += UNIT_GAP;
        self.words(unit);
    }

    /// As [`WellRow::room`].
    pub(in crate::workbench::surfaces) fn room(&mut self, width: f32) {
        self.x += width;
    }

    /// As [`WellRow::well`], holding `text`.
    pub(in crate::workbench::surfaces) fn well(&mut self, text: &str) {
        self.x += well_width(self.ui, text);
    }
}

/// How wide the well of `text` stands.
fn well_width(ui: &Ui, text: &str) -> f32 {
    let figures = |text: &str| {
        ui.painter()
            .layout_no_wrap(
                text.to_owned(),
                theme::field_mono(),
                Tokens::get(ui.ctx()).color.text,
            )
            .size()
            .x
    };
    figures(text).max(figures(WELL_LEAST)) + WELL_PAD
}

/// The text of every well, and the biases it was filled from.
#[derive(Debug, Clone, Default)]
pub(super) struct Drafts {
    filled_for: Option<BenchOf>,
    filled_from: Option<Biases>,
    filled_size: Option<DeviceSize>,
    /// A transistor's width and length, for a model of a size.
    size: Vec<String>,
    temperatures: String,
    wells: Vec<String>,
    /// The well whose text is not a number, and what it says.
    refused: Option<String>,
}

impl Drafts {
    /// Refill the wells of a transistor's size from `size`.
    fn fill_size(&mut self, size: Option<DeviceSize>) {
        self.filled_size = size;
        self.size = size.map_or_else(Vec::new, |size| {
            vec![number(size.width), number(size.length)]
        });
    }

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

    /// The text of every well of `fixture`'s strip: a transistor's size
    /// first, then the temperatures' where the bench draws a family at
    /// several.
    fn texts(&mut self, fixture: Fixture) -> Vec<&mut String> {
        let temperatures = fixture
            .temperature_family()
            .then_some(&mut self.temperatures);
        self.size
            .iter_mut()
            .chain(temperatures)
            .chain(&mut self.wells)
            .collect()
    }

    /// The size the wells say, or what is wrong with it.
    fn read_size(&self) -> Result<Option<DeviceSize>, String> {
        let (Some(filled), [width, length]) = (self.filled_size, self.size.as_slice()) else {
            return Ok(None);
        };
        let positive = |text: &str, what: &str| {
            parse(text).and_then(|value| {
                (value > 0.0)
                    .then_some(value)
                    .ok_or_else(|| format!("{what} is more than zero."))
            })
        };
        let of = if filled.fins {
            "The number of fins"
        } else {
            "The width"
        };
        Ok(Some(DeviceSize {
            width: positive(width, of)?,
            length: positive(length, "The length")?,
            ..filled
        }))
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

/// SPICE's scale letters, largest first, as a reader types them after a
/// value; under the last a value is in femto.
pub(in crate::workbench::surfaces) const SCALES: [(f64, &str); 9] = [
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

/// A value as the reader writes it: SPICE's scale letters, four figures.
pub(super) fn number(value: f64) -> String {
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
    rspice_vocabulary::quantity::parse_typed_value(text)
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

/// What the reader has just set in the strip.
#[derive(Debug, Default)]
pub(super) struct Set {
    pub(super) size: Option<DeviceSize>,
    pub(super) biases: Option<Biases>,
}

/// The strip for a transistor's `size` and `fixture`'s biases, as `shown`
/// holds them, each named as `device`'s bench names it, measured before
/// anything of it is laid out so that the band above can give it room beside
/// the bench choice.
///
/// Each bias is its name, then each value in a well as wide as the value,
/// its unit after it, a range's two joined by "to", in the words and wells
/// Results' instrument bar sets its controls in, every name, value and unit
/// on one baseline.
pub(super) struct BiasStrip<'d> {
    drafts: &'d mut Drafts,
    fixture: Fixture,
    size: Option<DeviceSize>,
    shown: Option<&'d Biases>,
    biases: Vec<Bias>,
    /// Each bias's name width and the width of what follows its name.
    measured: Vec<(f32, f32)>,
}

impl<'d> BiasStrip<'d> {
    /// `None` for a model of no size on a bench with no bias to set.
    pub(super) fn of(
        ui: &Ui,
        drafts: &'d mut Drafts,
        bench: BenchOf,
        device: CurveDevice,
        fixture: Fixture,
        size: Option<DeviceSize>,
        shown: Option<&'d Biases>,
    ) -> Option<Self> {
        // A well being typed in keeps its text; focus anywhere else, as in the
        // text of the model beside the strip, leaves the wells to follow.
        let wells = drafts.texts(fixture).len();
        let editing = drafts.filled_for == Some(bench)
            && ui.ctx().memory(|memory| {
                memory
                    .focused()
                    .is_some_and(|focused| (0..wells).any(|well| focused == well_id(well)))
            });
        let stands = drafts.filled_from.as_ref() == shown && drafts.filled_size == size;
        if drafts.filled_for != Some(bench) || (!editing && !stands) {
            drafts.fill_size(size);
            drafts.fill(bench, fixture, shown);
        }
        let biases = biases_of(device, fixture, size);
        if biases.is_empty() {
            return None;
        }
        let well_widths = drafts
            .texts(fixture)
            .iter()
            .map(|text| well_width(ui, text))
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
            .collect();
        Some(Self {
            drafts,
            fixture,
            size,
            shown,
            biases,
            measured,
        })
    }

    pub(super) fn len(&self) -> usize {
        self.biases.len()
    }

    /// How wide the first `count` biases stand on one row, `gap` apart.
    pub(super) fn row_width(&self, count: usize, gap: f32) -> f32 {
        let first = &self.measured[..count];
        let wide: f32 = first.iter().map(|(name, wells)| name + wells).sum();
        wide + gap * count.saturating_sub(1) as f32
    }

    /// The rows `room` wide that the biases after the first `count` need.
    pub(super) fn rows_after(&self, count: usize, room: f32) -> usize {
        Layout::of(&self.measured[count..], room).rows
    }

    /// Draw the biases: the first of them `beside` the bench choice on the
    /// band above, and the others on rows of their own under it, one row
    /// where it holds them, or a grid of as few rows as hold them, its
    /// columns lined up. Returns the size and the biases the reader has just
    /// set, each when it differs from what is shown.
    pub(super) fn show(self, ui: &mut Ui, beside: Option<Beside>) -> Set {
        let Self {
            drafts,
            fixture,
            size,
            shown,
            biases,
            measured,
        } = self;
        let t = Tokens::get(ui.ctx());
        let room = ui.available_width() - 2.0 * STRIP_INSET;
        let above = beside.as_ref().map_or(0, |beside| beside.count);
        let layout = Layout::of(&measured[above..], room);

        // Each row as tall as a bar, the last one's last point the strip's
        // rule. What a refused well says takes a row under the biases,
        // wherever they stand.
        let row_h = rspice_ui_kit::widgets::compact_page_bar_height(ui);
        let own_rows = layout.rows;
        let rows = own_rows + usize::from(drafts.refused.is_some());
        let own = Rect::from_min_size(
            ui.cursor().min,
            vec2(ui.available_width(), rows as f32 * row_h),
        );
        let band = beside.as_ref().map_or(own, |beside| match own_rows {
            0 => beside.room,
            _ => beside.room.union(own),
        });
        if rows > 0 {
            ui.allocate_rect(own, Sense::hover());
            ui.painter().rect_filled(own, 0.0, t.color.bg_panel);
            ui.painter().hline(
                own.x_range(),
                own.bottom() - 0.5,
                egui::Stroke::new(1.0, t.color.border),
            );
        }
        ui.interact(band, ui.id().with("bench-biases"), Sense::hover())
            .widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Other, ui.is_enabled(), "Bench biases")
            });
        let clip = band.intersect(ui.clip_rect());
        let mut content = ui.new_child(UiBuilder::new().max_rect(band));
        content.set_clip_rect(clip);
        // The biases a bench starts at may come with its first answer, and
        // nothing can be set in their place until then. The size stands.
        let mut waiting = ui.new_child(UiBuilder::new().max_rect(band));
        waiting.set_clip_rect(clip);
        waiting.disable();
        // Where each bias stands: its left, the top of its row, and the room
        // its name takes.
        let mut spots = Vec::with_capacity(biases.len());
        if let Some(Beside { room, gap, .. }) = beside {
            let mut left = room.left();
            for &(name, wells) in &measured[..above] {
                spots.push((left, room.top(), name));
                left += name + wells + gap;
            }
        }
        spots.extend(layout.spots.iter().map(|spot| {
            let top = own.top() + row_h * spot.row as f32;
            (own.left() + STRIP_INSET + spot.left, top, spot.name)
        }));
        let mut committed = false;
        let mut texts = drafts.texts(fixture);
        for (bias, (left, top, name)) in biases.iter().zip(spots) {
            let ui = if bias.sizes || shown.is_some() {
                &mut content
            } else {
                &mut waiting
            };
            let mut row = WellRow::new(ui, left, top + (row_h - 1.0) * 0.5);
            row.name(&bias.name);
            // The wells of a column start after its widest name.
            row.x = left + name + NAME_GAP;
            for (part, well) in bias.wells.clone().enumerate() {
                if part > 0 {
                    row.x += JOIN_GAP;
                    row.words("to");
                    row.x += JOIN_GAP;
                }
                let response = row.well(well_id(well), texts[well], &bias.label, false);
                committed |= taken(&response);
                row.unit(bias.unit);
            }
        }
        if let Some(refusal) = &drafts.refused {
            let line = Rect::from_min_max(
                pos2(
                    own.left() + STRIP_INSET,
                    own.top() + own_rows as f32 * row_h,
                ),
                pos2(own.right() - STRIP_INSET, own.bottom() - 1.0),
            );
            ui.new_child(UiBuilder::new().max_rect(line)).put(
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
            return Set::default();
        }
        let read = drafts.read_size().and_then(|size| {
            let biases = shown.map(|_| drafts.read(fixture)).transpose()?;
            Ok((size, biases))
        });
        match read {
            Ok((read, biases)) => {
                drafts.refused = None;
                Set {
                    size: read.filter(|_| read != size),
                    biases: biases.filter(|biases| Some(biases) != shown),
                }
            }
            Err(refusal) => {
                drafts.refused = Some(refusal);
                Set::default()
            }
        }
    }
}

/// What `fixture`'s strip sets, its wells by their places among the strip's
/// texts ([`Drafts::texts`]): the width and the length of a transistor of a
/// `size`, then the temperatures, where the bench draws a family at several,
/// then the bench's own biases.
fn biases_of(device: CurveDevice, fixture: Fixture, size: Option<DeviceSize>) -> Vec<Bias> {
    let mut biases = Vec::new();
    let mut wells = 0;
    if let Some(size) = size {
        let width = if size.fins {
            ("NFIN", "", "Number of fins")
        } else {
            ("W", "m", "Channel width")
        };
        for (name, unit, label) in [width, ("L", "m", "Channel length")] {
            biases.push(Bias {
                name: name.into(),
                unit,
                label: label.into(),
                wells: wells..wells + 1,
                sizes: true,
            });
            wells += 1;
        }
    }
    if fixture.temperature_family() {
        biases.push(Bias {
            name: "T".into(),
            unit: "\u{b0}C",
            label: "Temperatures".into(),
            wells: wells..wells + 1,
            sizes: false,
        });
        wells += 1;
    }
    for field in fixture.fields() {
        let first = wells;
        wells += match field.kind {
            BiasKind::Range { .. } => 2,
            BiasKind::Value | BiasKind::Steps => 1,
        };
        let name = field.name_for(device);
        biases.push(Bias {
            label: name.clone(),
            name,
            unit: field.unit,
            wells: first..wells,
            sizes: false,
        });
    }
    biases
}

/// Room for the first of a bench's biases on one row beside the bench choice.
pub(super) struct Beside {
    /// How many stand there.
    pub(super) count: usize,
    pub(super) room: Rect,
    /// The air between two biases there.
    pub(super) gap: f32,
}

/// One bias of the strip, or one dimension of a transistor: its name, its
/// unit, the name its wells are read out by, its wells, by their places among
/// the strip's texts, and which of the two it is.
struct Bias {
    name: std::borrow::Cow<'static, str>,
    unit: &'static str,
    label: std::borrow::Cow<'static, str>,
    wells: std::ops::Range<usize>,
    sizes: bool,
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
pub(in crate::workbench::surfaces) fn taken(response: &egui::Response) -> bool {
    response.lost_focus()
        || (response.has_focus()
            && response
                .ctx
                .input(|input| input.key_pressed(egui::Key::Enter)))
}
