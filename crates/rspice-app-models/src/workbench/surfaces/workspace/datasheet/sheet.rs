//! The datasheet points of a model as its Datasheet tab holds them: for each
//! bench the biases they were taken at, the unit of each column, and a band of
//! rows for every curve, each cell as the reader typed it. The points that
//! read are the model's; a cell that does not stays as it was typed, with why.

use std::sync::Arc;

use rspice_model_library::{DatasheetAxis, DatasheetCurve};
use rspice_simulation::model_curves::{
    CurveDevice, DatasheetPoints, Fixture, PlottedQuantity, TEMPERATURE, unit_scale, units_of,
};

use super::columns::{Bench, Given, condition, figures, well};
use super::heading::plain;
use super::table::{not_a_number, number, states_a_scale};

/// The temperature a datasheet is taken to mean where it gives none.
pub(super) const ROOM: &str = "25";

/// A row's two cells, as typed: the X value and the curve's.
pub(super) type Row = [String; 2];

/// Every point of a model, with what they come to: the points that read, and
/// what of the rest a save would leave out.
#[derive(Debug, Clone, PartialEq)]
pub struct Sheet {
    device: CurveDevice,
    benches: Vec<BenchSheet>,
    /// Points of curves no bench of the device draws, kept as they are.
    others: Vec<DatasheetCurve>,
    points: Arc<[DatasheetCurve]>,
    unread: Vec<String>,
}

/// The points of one bench.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct BenchSheet {
    pub(super) bench: Bench,
    /// The bias each of the bench's conditions was held at, empty where the
    /// datasheet does not say.
    pub(super) conditions: Vec<String>,
    pub(super) bands: Vec<Band>,
}

/// The points of one curve.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Band {
    /// Which of the bench's quantities the curve plots.
    pub(super) quantity: usize,
    /// The family value and the temperature it was drawn at.
    pub(super) step: String,
    pub(super) temperature: String,
    pub(super) rows: Arc<Vec<Row>>,
}

/// What a band's cells come to.
#[derive(Debug, Clone, Default)]
pub(super) struct BandRead {
    /// The points that read; none where the band has none to draw.
    pub(super) curve: Option<DatasheetCurve>,
    /// The row each point is in.
    pub(super) rows: Vec<usize>,
    /// Each row that is no point: the row, its cell at fault and why.
    pub(super) refused: Vec<(usize, usize, String)>,
    /// What keeps the whole band off the plot.
    pub(super) refusal: Option<String>,
}

impl Sheet {
    /// `points` as the tab lists them for `device`.
    pub(super) fn of(device: CurveDevice, points: &[DatasheetCurve]) -> Self {
        let mut benches: Vec<BenchSheet> = Vec::new();
        let mut others = Vec::new();
        for curve in points {
            let Some(fixture) = DatasheetPoints::of(device, curve).map(|points| points.fixture)
            else {
                others.push(curve.clone());
                continue;
            };
            let at = benches
                .iter()
                .position(|held| held.bench.fixture == fixture)
                .unwrap_or_else(|| {
                    benches.push(BenchSheet::begun_by(Bench::new(device, fixture), curve));
                    benches.len() - 1
                });
            benches[at].add_stored(curve);
        }
        Self::build(device, benches, others)
    }

    fn build(device: CurveDevice, benches: Vec<BenchSheet>, others: Vec<DatasheetCurve>) -> Self {
        let mut points = Vec::new();
        let mut unread = Vec::new();
        for sheet in &benches {
            for band in &sheet.bands {
                let read = sheet.read(band);
                unread.extend(sheet.left_out(band, &read));
                points.extend(read.curve);
            }
        }
        points.extend(others.iter().cloned());
        Self {
            device,
            benches,
            others,
            points: points.into(),
            unread,
        }
    }

    /// The sheet for `device`: itself where the device is measured on the
    /// same benches, as a transistor turned from n-type to p-type is.
    pub(super) fn for_device(&self, device: CurveDevice) -> Option<Self> {
        if device.fixtures() != self.device.fixtures() {
            return None;
        }
        let mut benches = self.benches.clone();
        for sheet in &mut benches {
            sheet.bench.device = device;
        }
        Some(Self::build(device, benches, self.others.clone()))
    }

    pub(super) const fn device(&self) -> CurveDevice {
        self.device
    }

    /// The points that read, as the model keeps them.
    pub(in crate::workbench::surfaces::workspace) const fn points(&self) -> &Arc<[DatasheetCurve]> {
        &self.points
    }

    /// What of the sheet is not among its points, each row or curve with why.
    pub fn unread(&self) -> &[String] {
        &self.unread
    }

    pub(super) fn bench(&self, fixture: Fixture) -> Option<&BenchSheet> {
        self.benches
            .iter()
            .find(|held| held.bench.fixture == fixture)
    }

    /// The sheet with `bench` in place of the same bench's.
    pub(super) fn with(&self, bench: BenchSheet) -> Self {
        let mut benches = self.benches.clone();
        match benches
            .iter_mut()
            .find(|held| held.bench.fixture == bench.bench.fixture)
        {
            Some(held) => *held = bench,
            None => benches.push(bench),
        }
        Self::build(self.device, benches, self.others.clone())
    }
}

impl BenchSheet {
    /// A bench with no points, its conditions as `conditions` has them.
    pub(super) fn new(bench: Bench, conditions: Vec<String>) -> Self {
        Self {
            bench,
            conditions,
            bands: Vec::new(),
        }
    }

    /// A bench with no points yet, in the units and at the biases of `curve`.
    fn begun_by(mut bench: Bench, curve: &DatasheetCurve) -> Self {
        let known = |unit: &str, plain: &str| {
            units_of(plain)
                .into_iter()
                .find(|known| *known == unit)
                .unwrap_or_default()
        };
        bench.x_unit = known(&curve.x.unit, bench.plots.x.unit);
        let conditions = bench
            .plots
            .conditions
            .iter()
            .map(|quantity| {
                let stated = curve.condition(quantity.name);
                stated.map(well).unwrap_or_default()
            })
            .collect();
        let mut sheet = Self::new(bench, conditions);
        if let Some(quantity) = sheet.quantity_named(&curve.y.quantity) {
            let plain = sheet.bench.plots.curves[quantity].unit;
            sheet.set_unit(plain, known(&curve.y.unit, plain));
        }
        sheet
    }

    fn quantity_named(&self, name: &str) -> Option<usize> {
        let mut curves = self.bench.plots.curves.iter();
        curves.position(|quantity| quantity.name == name)
    }

    /// Add the band of `curve`, as the project keeps it.
    fn add_stored(&mut self, curve: &DatasheetCurve) {
        let quantity = self.quantity_named(&curve.y.quantity).unwrap_or_default();
        let plain_unit = self.bench.plots.curves[quantity].unit;
        // Points kept in another unit are listed in the column's.
        let factor = |from: &str, to: &str, plain: &str| {
            let (from, to) = (unit_scale(from, plain), unit_scale(to, plain));
            from.zip(to).map_or(1.0, |(from, to)| from / to)
        };
        let along = factor(&curve.x.unit, self.bench.x_unit, self.bench.plots.x.unit);
        let up = factor(&curve.y.unit, self.bench.units[quantity], plain_unit);
        let typed = |value: f64, factor: f64| {
            figures(if factor == 1.0 {
                value
            } else {
                plain(value * factor)
            })
        };
        let at = |name: &str| curve.condition(name).map(well).unwrap_or_default();
        self.bands.push(Band {
            quantity,
            step: self
                .bench
                .plots
                .step
                .map_or(String::new(), |step| at(step.name)),
            temperature: at(TEMPERATURE.name),
            rows: Arc::new(
                curve
                    .points
                    .iter()
                    .map(|(x, y)| [typed(*x, along), typed(*y, up)])
                    .collect(),
            ),
        });
    }

    /// Whether the bench's curves are told from one another: one that draws a
    /// single curve has no other to add.
    pub(super) fn takes_more_curves(&self) -> bool {
        self.bench.plots.step.is_some()
            || self.bench.fixture.temperature_family()
            || self.bench.plots.curves.len() > 1
    }

    /// A band with no points: the `first` of a bench is at room temperature,
    /// and one added to others waits for what tells it from them.
    pub(super) fn blank(&self, first: bool) -> Band {
        let room = first && self.bench.fixture.temperature_family();
        Band {
            temperature: if room { ROOM.to_owned() } else { String::new() },
            ..Band::default()
        }
    }

    /// Whether the band at `at` holds nothing a reader put there: a curve of
    /// a family is told by its step, and the first is at room temperature
    /// with nothing said.
    pub(super) fn is_blank(&self, at: usize) -> bool {
        let band = &self.bands[at];
        let temperature = band.temperature.trim();
        band.rows.is_empty()
            && band.step.trim().is_empty()
            && (temperature.is_empty()
                || self.bench.plots.step.is_some()
                || (self.bands.len() == 1 && temperature == ROOM))
    }

    /// Put every curve's quantity in `plain` to `unit`: the numbers stay as
    /// they were read, and are read in it.
    pub(super) fn set_unit(&mut self, plain: &str, unit: &'static str) {
        let bench = &mut self.bench;
        for (held, quantity) in bench.units.iter_mut().zip(&bench.plots.curves) {
            if quantity.unit == plain {
                *held = unit;
            }
        }
    }

    /// Type `text` into a cell; the row after a band's last begins a point,
    /// and a row left with nothing in it goes.
    pub(super) fn set_cell(&mut self, band: usize, row: usize, cell: usize, text: &str) {
        let Some(band) = self.bands.get_mut(band) else {
            return;
        };
        let rows = Arc::make_mut(&mut band.rows);
        if row >= rows.len() {
            rows.push(Row::default());
        }
        let row = row.min(rows.len() - 1);
        text.trim().clone_into(&mut rows[row][cell]);
        if rows[row].iter().all(String::is_empty) {
            rows.remove(row);
        }
    }

    /// Take out `rows`, each by its band and its place there. A band whose
    /// every row goes, goes with them.
    pub(super) fn remove(&mut self, rows: &[(usize, usize)]) {
        for at in (0..self.bands.len()).rev() {
            let band = &mut self.bands[at];
            let gone = rows
                .iter()
                .filter(|(of, row)| *of == at && *row < band.rows.len())
                .map(|(_, row)| *row)
                .collect::<Vec<_>>();
            if gone.is_empty() {
                continue;
            }
            let mut row = 0;
            Arc::make_mut(&mut band.rows).retain(|_| {
                row += 1;
                !gone.contains(&(row - 1))
            });
            if band.rows.is_empty() {
                self.bands.remove(at);
            }
        }
    }

    /// Take out the bands that hold nothing a reader put there.
    pub(super) fn tidy(&mut self) {
        for at in (0..self.bands.len()).rev() {
            if self.is_blank(at) {
                self.bands.remove(at);
            }
        }
    }

    /// Add the curves of a table: to the band taken at the same biases, or
    /// as a band of their own. One that says nothing of itself goes `into` a
    /// band, after a row of it, and the rows it took there are returned.
    pub(super) fn take(
        &mut self,
        given: Given,
        into: Option<(usize, usize)>,
    ) -> Result<Option<std::ops::Range<usize>>, String> {
        if self.bands.iter().any(|band| !band.rows.is_empty()) {
            self.refuse_other_biases(&given.conditions)?;
        } else {
            // The first points set the units of the columns and the biases.
            if let Some(first) = given.curves.first() {
                self.bench.x_unit = first.x_unit;
            }
            if into.is_none() {
                for curve in &given.curves {
                    let plain = self.bench.plots.curves[curve.quantity].unit;
                    self.set_unit(plain, curve.y_unit);
                }
            }
        }
        for (held, stated) in self.conditions.iter_mut().zip(&given.conditions) {
            if let Some(stated) = stated {
                *held = well(*stated);
            }
        }
        if into.is_none() {
            self.tidy();
        }
        let mut took = None;
        for curve in given.curves {
            if let Some((band, row)) = into {
                let quantity = self.bands[band].quantity;
                let scaled = curve.rows.iter().any(|[_, y]| states_a_scale(y));
                let unit = if scaled {
                    self.bench.plots.curves[quantity].unit
                } else {
                    self.bench.units[quantity]
                };
                let rows = self.in_columns_units(curve.rows, curve.x_unit, quantity, unit);
                let held = Arc::make_mut(&mut self.bands[band].rows);
                let at = row.min(held.len());
                took = Some(at..at + rows.len());
                held.splice(at..at, rows);
                continue;
            }
            let same = |band: &Band| {
                band.quantity == curve.quantity
                    && self.same_bias(self.bench.plots.step, &band.step, &curve.step)
                    && self.same_bias(Some(TEMPERATURE), &band.temperature, &curve.temperature)
            };
            let band = self.bands.iter().position(same).unwrap_or_else(|| {
                self.bands.push(Band {
                    quantity: curve.quantity,
                    step: curve.step,
                    temperature: curve.temperature,
                    rows: Arc::default(),
                });
                self.bands.len() - 1
            });
            let rows =
                self.in_columns_units(curve.rows, curve.x_unit, curve.quantity, curve.y_unit);
            Arc::make_mut(&mut self.bands[band].rows).extend(rows);
        }
        Ok(took)
    }

    /// `rows`, given in `x_unit` and `y_unit`, as the columns list them.
    fn in_columns_units(
        &self,
        rows: Vec<Row>,
        x_unit: &str,
        quantity: usize,
        y_unit: &str,
    ) -> Vec<Row> {
        let bench = &self.bench;
        let plain_unit = bench.plots.curves[quantity].unit;
        rows.into_iter()
            .map(|[x, y]| {
                [
                    converted(x, x_unit, bench.x_unit, bench.plots.x.unit),
                    converted(y, y_unit, bench.units[quantity], plain_unit),
                ]
            })
            .collect()
    }

    /// Whether two biases of `quantity`, as typed, are the same to the bench.
    fn same_bias(&self, quantity: Option<PlottedQuantity>, left: &str, right: &str) -> bool {
        let read = |typed: &str| {
            let value = quantity.zip(number(typed));
            value.map(|(quantity, value)| plain(self.bench.oriented(quantity, value)))
        };
        match (read(left), read(right)) {
            (None, None) => left.trim() == right.trim(),
            (left, right) => left == right,
        }
    }

    /// Refuse points `stated` at another bias than the bench's: its curves
    /// are drawn at one.
    fn refuse_other_biases(&self, stated: &[Option<f64>]) -> Result<(), String> {
        let held = self.bench.plots.conditions.iter().zip(&self.conditions);
        for ((quantity, held), stated) in held.zip(stated) {
            let Some(stated) = stated.map(well) else {
                continue;
            };
            if number(held).is_some() && !self.same_bias(Some(*quantity), held, &stated) {
                let name = self.bench.shown(*quantity);
                let unit = quantity.unit;
                return Err(format!(
                    "These points were taken at {name} {stated} {unit}, and the ones in the table \
                     at {held} {unit}. The curves are drawn at one {name}, so nothing was added."
                ));
            }
        }
        Ok(())
    }

    /// What the cells of `band` come to.
    pub(super) fn read(&self, band: &Band) -> BandRead {
        let mut read = BandRead::default();
        let bench = &self.bench;
        let quantities = [bench.plots.x, bench.plots.curves[band.quantity]];
        let units = [bench.x_unit, bench.units[band.quantity]];
        let mut points = Vec::with_capacity(band.rows.len());
        for (at, row) in band.rows.iter().enumerate() {
            let mut values = [0.0; 2];
            let mut refused = None;
            for cell in 0..2 {
                match cell_value(&row[cell], units[cell], quantities[cell].unit) {
                    Ok(Some(value)) => values[cell] = bench.oriented(quantities[cell], value),
                    Ok(None) => {
                        let name = bench.shown(quantities[cell]);
                        refused.get_or_insert((cell, format!("{name} has no value here.")));
                    }
                    // A cell that is no number is said before an empty one.
                    Err(why) => {
                        refused = refused
                            .filter(|(held, _)| !row[*held].is_empty())
                            .or(Some((cell, why)));
                    }
                }
            }
            match refused {
                Some((cell, why)) => read.refused.push((at, cell, why)),
                None => {
                    read.rows.push(at);
                    points.push((values[0], values[1]));
                }
            }
        }
        match self.taken_at(band) {
            Err(refusal) => {
                if !band.rows.is_empty() {
                    read.refusal = Some(refusal);
                }
                read.rows.clear();
            }
            Ok(conditions) if !points.is_empty() => {
                let axis = |cell: usize| DatasheetAxis {
                    quantity: quantities[cell].name.to_owned(),
                    unit: units[cell].to_owned(),
                };
                read.curve = Some(DatasheetCurve {
                    x: axis(0),
                    y: axis(1),
                    conditions,
                    points,
                });
            }
            Ok(_) => {}
        }
        read
    }

    /// The biases `band` was taken at, its step first and its temperature
    /// last, or what keeps its points from standing on a curve.
    fn taken_at(
        &self,
        band: &Band,
    ) -> Result<Vec<rspice_model_library::DatasheetCondition>, String> {
        let bench = &self.bench;
        let mut conditions = Vec::new();
        if let Some(step) = bench.plots.step {
            let typed = band.step.trim();
            if typed.is_empty() {
                let name = bench.shown(step);
                return Err(format!("Give the {name} this curve was drawn at."));
            }
            let value = number(typed).ok_or_else(|| not_a_number(typed))?;
            conditions.push(condition(step, bench.oriented(step, value)));
        }
        for (quantity, typed) in bench.plots.conditions.iter().zip(&self.conditions) {
            // A bias that is no number is said at its own well.
            if let Some(value) = number(typed) {
                conditions.push(condition(*quantity, bench.oriented(*quantity, value)));
            }
        }
        let typed = band.temperature.trim();
        if bench.fixture.temperature_family() && !typed.is_empty() {
            let value = number(typed).ok_or_else(|| not_a_number(typed))?;
            conditions.push(condition(TEMPERATURE, value));
        }
        Ok(conditions)
    }

    /// What `read` leaves out of the model's points, as a save says it.
    fn left_out(&self, band: &Band, read: &BandRead) -> Vec<String> {
        let title = self.bench.fixture.title();
        if let Some(refusal) = &read.refusal {
            return vec![format!(
                "The points of one {title} curve are not saved. {refusal}"
            )];
        }
        let curve = self.name(band);
        let curve = if self.bands.len() > 1 && !curve.is_empty() {
            format!("{title} at {curve}")
        } else {
            title.to_owned()
        };
        let mut left = read
            .refused
            .iter()
            .map(|(row, _, why)| format!("Row {} of {curve} is not saved. {why}", row + 1))
            .collect::<Vec<_>>();
        // A bias is the whole bench's: it is said once, with its first band.
        if self
            .bands
            .first()
            .is_some_and(|first| std::ptr::eq(first, band))
        {
            left.extend(
                self.bench
                    .plots
                    .conditions
                    .iter()
                    .zip(&self.conditions)
                    .filter(|(_, typed)| !typed.trim().is_empty() && number(typed).is_none())
                    .map(|(quantity, typed)| {
                        let name = self.bench.shown(*quantity);
                        format!("{name} of {title} is not saved. {}", not_a_number(typed))
                    }),
            );
        }
        left
    }

    /// What tells `band` from the others, in words: its quantity where the
    /// bench has several, its step and its temperature.
    pub(super) fn name(&self, band: &Band) -> String {
        let bench = &self.bench;
        let mut words = Vec::new();
        if bench.plots.curves.len() > 1 {
            words.push(bench.shown(bench.plots.curves[band.quantity]));
        }
        if let Some(step) = bench.plots.step
            && !band.step.is_empty()
        {
            words.push(format!("{} {} {}", bench.shown(step), band.step, step.unit));
        }
        if !band.temperature.is_empty() {
            words.push(format!("{} {}", band.temperature, TEMPERATURE.unit));
        }
        words.join(", ")
    }
}

/// The value typed into a cell of a column in `unit`, whose quantity is in
/// `plain`; nothing for an empty cell, and why for one that is no value.
fn cell_value(typed: &str, unit: &str, plain: &str) -> Result<Option<f64>, String> {
    if typed.is_empty() {
        return Ok(None);
    }
    let value = number(typed).ok_or_else(|| not_a_number(typed))?;
    if unit != plain && states_a_scale(typed) {
        return Err(format!(
            "\u{201c}{typed}\u{201d} has a scale of its own, and the column is in {unit}."
        ));
    }
    Ok(Some(value))
}

/// `typed`, in `from`, as the same quantity reads in `to`.
fn converted(typed: String, from: &str, to: &str, plain_unit: &str) -> String {
    if from == to {
        return typed;
    }
    let scale = unit_scale(from, plain_unit).zip(unit_scale(to, plain_unit));
    match number(&typed).zip(scale) {
        Some((value, (from, to))) => figures(plain(value * from / to)),
        None => typed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_simulation::model_curves::Polarity;

    const NPN: CurveDevice = CurveDevice::Bipolar(Polarity::N);

    fn bench(fixture: Fixture) -> BenchSheet {
        BenchSheet::new(Bench::new(NPN, fixture), vec!["5".to_owned()])
    }

    fn rows(band: &Band) -> Vec<[&str; 2]> {
        let cells = band.rows.iter();
        cells.map(|[x, y]| [x.as_str(), y.as_str()]).collect()
    }

    #[test]
    fn a_cell_that_is_no_number_stays_and_the_other_points_stand() {
        let mut sheet = bench(Fixture::BipolarGain);
        sheet.bands.push(sheet.blank(true));
        for (row, typed) in [["1m", "150"], ["3m", "n/a"], ["", "90"]]
            .iter()
            .enumerate()
        {
            sheet.set_cell(0, row, 0, typed[0]);
            let row = row.min(sheet.bands[0].rows.len());
            sheet.set_cell(0, row, 1, typed[1]);
        }
        let read = sheet.read(&sheet.bands[0]);
        let curve = read.curve.expect("one point reads");
        assert_eq!(curve.points, [(1.0e-3, 150.0)]);
        assert_eq!(curve.condition("VCE"), Some(5.0));
        assert_eq!(curve.condition("T"), Some(25.0));
        assert_eq!(read.refused.len(), 2);
        assert_eq!(read.refused[0].2, "\u{201c}n/a\u{201d} is not a number.");
        assert_eq!(read.refused[1].2, "IC has no value here.");

        let whole = Sheet::of(NPN, &[]).with(sheet.clone());
        assert_eq!(whole.points().len(), 1);
        assert_eq!(
            whole.unread()[0],
            "Row 2 of Current gain is not saved. \u{201c}n/a\u{201d} is not a number."
        );

        // In milliamps the number with a scale of its own is none.
        sheet.bench.x_unit = "mA";
        let read = sheet.read(&sheet.bands[0]);
        assert_eq!(
            read.refused[0].2,
            "\u{201c}1m\u{201d} has a scale of its own, and the column is in mA."
        );
    }

    #[test]
    fn a_familys_curve_waits_for_its_step() {
        let mut sheet = bench(Fixture::BipolarOutput);
        sheet.bands.push(sheet.blank(true));
        sheet.set_cell(0, 0, 0, "1");
        sheet.set_cell(0, 0, 1, "2m");
        let read = sheet.read(&sheet.bands[0]);
        assert!(read.curve.is_none());
        assert_eq!(
            read.refusal.as_deref(),
            Some("Give the IB this curve was drawn at.")
        );
        sheet.bands[0].step = "20u".to_owned();
        let curve = sheet.read(&sheet.bands[0]).curve.expect("it reads");
        assert_eq!(curve.condition("IB"), Some(20.0e-6));
    }

    #[test]
    fn rows_go_and_take_an_emptied_band_with_them() {
        let mut sheet = bench(Fixture::BipolarOutput);
        for step in ["20u", "40u"] {
            sheet.bands.push(Band {
                step: step.to_owned(),
                ..Band::default()
            });
            let band = sheet.bands.len() - 1;
            for (row, value) in ["1", "2"].iter().enumerate() {
                sheet.set_cell(band, row, 0, value);
                sheet.set_cell(band, row, 1, value);
            }
        }
        sheet.remove(&[(0, 0), (0, 1), (1, 0), (1, 2)]);
        assert_eq!(sheet.bands.len(), 1);
        assert_eq!(sheet.bands[0].step, "40u");
        assert_eq!(rows(&sheet.bands[0]), [["2", "2"]]);
        // Both cells of a row cleared, the row goes.
        sheet.set_cell(0, 0, 0, "");
        sheet.set_cell(0, 0, 1, " ");
        assert!(sheet.bands[0].rows.is_empty());
    }

    #[test]
    fn stored_points_are_listed_as_they_are_kept() {
        let curve = |unit: &str, step: f64, points: Vec<(f64, f64)>| DatasheetCurve {
            x: DatasheetAxis {
                quantity: "VCE".to_owned(),
                unit: "V".to_owned(),
            },
            y: DatasheetAxis {
                quantity: "IC".to_owned(),
                unit: unit.to_owned(),
            },
            conditions: vec![
                condition(
                    Bench::new(NPN, Fixture::BipolarOutput).plots.step.unwrap(),
                    step,
                ),
                condition(TEMPERATURE, 25.0),
            ],
            points,
        };
        let stored = vec![
            curve("mA", 20.0e-6, vec![(0.5, 3.4), (5.0, 3.8)]),
            curve("mA", 40.0e-6, vec![(0.5, 7.1)]),
        ];
        let sheet = Sheet::of(NPN, &stored);
        assert_eq!(**sheet.points(), *stored);
        let held = sheet.bench(Fixture::BipolarOutput).expect("the bench");
        assert_eq!(held.bands[0].step, "20u");
        assert_eq!(rows(&held.bands[0]), [["0.5", "3.4"], ["5", "3.8"]]);
        // One column is in one unit, whatever each curve was kept in.
        let mixed = Sheet::of(
            NPN,
            &[stored[0].clone(), curve("A", 40.0e-6, vec![(0.5, 7.1e-3)])],
        );
        let held = mixed.bench(Fixture::BipolarOutput).expect("the bench");
        assert_eq!(rows(&held.bands[1]), [["0.5", "7.1"]]);
    }
}
