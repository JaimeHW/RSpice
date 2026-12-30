//! The fields values are typed into on the Results sheets.
//!
//! A sheet's field prints its value as the sheet prints readings and reads
//! what is typed by the same rules, so `10 MHz` in a field is the `10 MHz`
//! beside it. What was typed and not taken stays in the field, and the row
//! it stands in says why.

use egui::{Id, Rect, Ui};
use rspice_results::number_format::typed::FieldUnit;
use rspice_ui_kit::panels::property_row_control;
use rspice_ui_kit::widgets::{EntryField, EntryOutput, bar_field_refusal, grid_field_refusal};

/// A field that holds one quantity.
#[must_use = "a quantity field does nothing until it is shown"]
pub struct QuantityField<'a> {
    id: Id,
    label: &'a str,
    value: Option<f64>,
    unit: &'a FieldUnit,
    width: f32,
    empty: Option<&'a str>,
}

impl<'a> QuantityField<'a> {
    /// A field named `label` that holds `value`, printed and read in `unit`,
    /// `width` wide.
    pub fn new(
        id: Id,
        label: &'a str,
        value: Option<f64>,
        unit: &'a FieldUnit,
        width: f32,
    ) -> Self {
        Self {
            id,
            label,
            value,
            unit,
            width,
            empty: None,
        }
    }

    /// Let the field be emptied, and stand `means` faint in it while it is.
    pub fn may_be_empty(mut self, means: &'a str) -> Self {
        self.empty = Some(means);
        self
    }

    /// Draw the field, and take a value typed into it that `check` lets by;
    /// `None` is an emptied field.
    pub fn show(
        self,
        ui: &mut Ui,
        check: impl FnOnce(Option<f64>) -> Result<(), String>,
    ) -> EntryOutput<Option<f64>> {
        let shown = self
            .value
            .map_or_else(String::new, |value| self.unit.print(value));
        EntryField::new(self.id, self.label, &shown, self.width)
            .hint(self.empty.unwrap_or(""))
            .show(ui, |text| {
                let value = if text.is_empty() && self.empty.is_some() {
                    None
                } else {
                    Some(self.unit.read(text)?)
                };
                check(value).map(|()| value)
            })
    }
}

/// A property row for a quantity the reader types: `label` in the label
/// column, the field in the value column, and under them why it was refused.
/// What was entered; `None` in it is an emptied field, which `means` lets by
/// and says what it stands for. `sheet` names whose row it is.
pub(crate) fn quantity_row(
    ui: &mut Ui,
    sheet: &str,
    label: &str,
    value: Option<f64>,
    unit: &FieldUnit,
    means: Option<&str>,
    check: impl FnOnce(Option<f64>) -> Result<(), String>,
) -> Option<Option<f64>> {
    let output = property_row_control(ui, label, |ui| {
        let id = Id::new(sheet).with(label);
        let mut field = QuantityField::new(id, label, value, unit, ui.available_width());
        if let Some(means) = means {
            field = field.may_be_empty(means);
        }
        field.show(ui, check)
    });
    let mut refused = RowRefusal::default();
    let entered = refused.note(output);
    refused.in_panel(ui);
    entered
}

/// A field that holds several values of one unit, which commas or spaces
/// tell apart.
#[must_use = "a values field does nothing until it is shown"]
pub struct ValuesField<'a> {
    pub id: Id,
    pub label: &'a str,
    pub values: &'a [f64],
    pub unit: &'a FieldUnit,
    pub width: f32,
    /// What stands faint in the field while it lists none.
    pub hint: &'a str,
}

impl ValuesField<'_> {
    /// Draw the field, and take a list typed into it that `check` lets by.
    pub fn show(
        self,
        ui: &mut Ui,
        check: impl FnOnce(&[f64]) -> Result<(), String>,
    ) -> EntryOutput<Vec<f64>> {
        let shown = self.unit.print_list(self.values);
        EntryField::new(self.id, self.label, &shown, self.width)
            .hint(self.hint)
            .show(ui, |text| {
                let values = self.unit.read_list(text)?;
                check(&values).map(|()| values)
            })
    }
}

/// What a row's fields hold and will not take: the first reason, and where
/// its field stands.
#[derive(Debug, Default)]
pub struct RowRefusal(Option<(String, Rect)>);

impl RowRefusal {
    /// Keep why `output`'s field refused, and hand on what was entered in
    /// it.
    pub fn note<T>(&mut self, output: EntryOutput<T>) -> Option<T> {
        if let Some(reason) = &output.refusal {
            self.say(reason, output.response.rect);
        }
        output.entered
    }

    /// Keep `reason`, why the field at `field` was refused by what reads it
    /// after the row.
    pub fn say(&mut self, reason: &str, field: Rect) {
        self.0.get_or_insert_with(|| (reason.to_owned(), field));
    }

    /// Say it under the field, on a bar.
    pub fn on_bar(self, ui: &Ui) {
        if let Some((reason, field)) = self.0 {
            bar_field_refusal(ui, field, &reason);
        }
    }

    /// Say it in a row of its own, after the row of a menu's grid that was
    /// ended.
    pub fn in_grid(self, ui: &mut Ui) {
        if let Some((reason, _)) = self.0 {
            grid_field_refusal(ui, &reason);
        }
    }

    /// Say it in a line of its own, after the row of a panel.
    pub fn in_panel(self, ui: &mut Ui) {
        rspice_ui_kit::panels::field_refusal(
            ui,
            self.0.as_ref().map(|(reason, _)| reason.as_str()),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Context, Event, Key, Modifiers};
    use rspice_ui_kit::raster::HeadlessContext as _;

    /// One quantity field over a stored value.
    struct Bench {
        ctx: Context,
        field: Id,
        unit: FieldUnit,
        value: Option<f64>,
        entries: usize,
        refusal: Option<String>,
    }

    impl Bench {
        fn new(unit: &str, value: f64) -> Self {
            let ctx = Context::default();
            rspice_ui_kit::Theme::default().apply(&ctx);
            let mut bench = Self {
                ctx,
                field: Id::NULL,
                unit: FieldUnit::new(unit),
                value: Some(value),
                entries: 0,
                refusal: None,
            };
            bench.frame(Vec::new());
            bench
        }

        fn frame(&mut self, events: Vec<Event>) {
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let ctx = self.ctx.clone();
            let _ = ctx.run_headless(input, |ui| {
                let output =
                    QuantityField::new(Id::new("limit"), "Limit", self.value, &self.unit, 90.0)
                        .may_be_empty("none")
                        .show(ui, |_| Ok(()));
                self.field = output.response.id;
                self.refusal = output.refusal;
                if let Some(value) = output.entered {
                    self.value = value;
                    self.entries += 1;
                }
            });
        }

        /// Click in the field, clear it and type `text` when there is one,
        /// and click away.
        fn edit(&mut self, text: Option<&str>) {
            self.ctx
                .memory_mut(|memory| memory.request_focus(self.field));
            self.frame(Vec::new());
            if let Some(text) = text {
                let press = |key, modifiers| Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                };
                self.frame(vec![
                    press(Key::A, Modifiers::COMMAND),
                    press(Key::Backspace, Modifiers::NONE),
                    Event::Text(text.to_owned()),
                ]);
            }
            self.ctx
                .memory_mut(|memory| memory.surrender_focus(self.field));
            self.frame(Vec::new());
        }
    }

    #[test]
    fn a_limit_is_changed_only_by_what_is_typed_and_reads_as_it_is_printed() {
        let mut bench = Bench::new("Hz", 12.0e6);
        bench.edit(None);
        assert_eq!((bench.value, bench.entries), (Some(12.0e6), 0));
        for (typed, value) in [
            ("11 MHz", Some(11.0e6)),
            ("12meg", Some(12.0e6)),
            ("", None),
            ("10M", Some(10.0e6)),
        ] {
            bench.edit(Some(typed));
            assert_eq!(bench.value, value, "{typed:?}");
        }

        let mut bench = Bench::new("V", -1.234_56);
        bench.edit(None);
        assert_eq!((bench.value, bench.entries), (Some(-1.234_56), 0));
        bench.edit(Some("\u{2212}600 mV"));
        assert_eq!(bench.value, Some(-0.6));
        bench.edit(Some("high"));
        assert_eq!(bench.value, Some(-0.6));
        assert!(bench.refusal.is_some());
    }
}
