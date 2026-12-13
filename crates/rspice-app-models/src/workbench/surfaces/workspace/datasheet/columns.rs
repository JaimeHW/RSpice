//! Which quantity each column of a table holds, read off its heading or
//! chosen by the reader, and the curves the columns make.

use rspice_model_library::DatasheetCondition;
use rspice_simulation::model_curves::{
    BenchPlots, CurveDevice, Fixture, PlottedQuantity, TEMPERATURE, unit_scale,
};

use super::heading::{self, Heading, Stated, names, plain};
use super::sheet::{ROOM, Row};
use super::table::{Block, Table, number, states_a_scale};

/// The curves one bench draws of one kind of device, and the units its
/// datasheet points are listed in.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Bench {
    pub(super) device: CurveDevice,
    pub(super) fixture: Fixture,
    pub(super) plots: BenchPlots,
    pub(super) x_unit: &'static str,
    /// One for each quantity the bench's curves plot.
    pub(super) units: Vec<&'static str>,
}

impl Bench {
    pub(super) fn new(device: CurveDevice, fixture: Fixture) -> Self {
        let plots = fixture.plots();
        Self {
            device,
            fixture,
            x_unit: plots.x.unit,
            units: plots.curves.iter().map(|curve| curve.unit).collect(),
            plots,
        }
    }

    /// `quantity` as the bench's plot of the device names it.
    pub(super) fn shown(&self, quantity: PlottedQuantity) -> String {
        quantity.shown_for(self.device).into_owned()
    }

    /// The quantity a column that `holds` one is measured in.
    pub(super) fn quantity(&self, holds: Holds) -> Option<PlottedQuantity> {
        match holds {
            Holds::Undecided | Holds::Unused => None,
            Holds::X => Some(self.plots.x),
            Holds::Curve(curve) => self.plots.curves.get(curve).copied(),
            Holds::Step => self.plots.step,
            Holds::Temperature => Some(TEMPERATURE),
        }
    }

    /// Everything a column can hold, in the order a reader chooses from.
    pub(super) fn choices(&self) -> Vec<Holds> {
        let mut choices = vec![Holds::X];
        choices.extend((0..self.plots.curves.len()).map(Holds::Curve));
        choices.extend(self.plots.step.map(|_| Holds::Step));
        if self.fixture.temperature_family() {
            choices.push(Holds::Temperature);
        }
        choices.push(Holds::Unused);
        choices
    }

    /// The unit a column that `holds` one is listed in.
    pub(super) fn unit_of(&self, holds: Holds) -> &'static str {
        match holds {
            Holds::X => self.x_unit,
            Holds::Curve(curve) => self.units.get(curve).copied().unwrap_or_default(),
            _ => self.quantity(holds).map_or("", |quantity| quantity.unit),
        }
    }

    /// `value` of `quantity` as the bench reads it. A p-type device's bench
    /// reads magnitudes, so a value written with the device's own sign is
    /// turned over; only a junction gate's voltage runs below zero.
    pub(super) fn oriented(&self, quantity: PlottedQuantity, value: f64) -> f64 {
        if !self.device.mirrors(quantity.unit) {
            return value;
        }
        let below = quantity.name == "VGS"
            && matches!(self.device, CurveDevice::Jfet(_) | CurveDevice::Mesfet(_));
        if below { -value.abs() } else { value.abs() }
    }
}

/// What a column holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Holds {
    /// Its heading does not say, and the reader has not.
    Undecided,
    Unused,
    X,
    /// One of the quantities the bench's curves plot.
    Curve(usize),
    /// The value of the bench's family each row was taken at.
    Step,
    /// The temperature each row was taken at.
    Temperature,
}

/// One column of the table, as its heading says and the reader sets it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Column {
    /// The table it is in and its place there.
    pub(super) block: usize,
    pub(super) at: usize,
    /// What the reader knows it by: its heading, or its number.
    pub(super) title: String,
    /// What its heading calls the quantity; empty where it says nothing.
    name: String,
    /// The unit its heading gives, as written.
    written_unit: String,
    /// Some of its numbers state a scale of their own.
    scaled: bool,
    pub(super) holds: Holds,
    pub(super) unit: &'static str,
    /// The family value and the temperature its curve was drawn at, where
    /// the headings state them.
    step: Option<f64>,
    temperature: Option<f64>,
}

impl Column {
    /// Set what the column holds. It is in the unit its heading gives, where
    /// that is one of the quantity; numbers with scales of their own are in
    /// the plain one, and any others in the one the bench's points are
    /// listed in.
    pub(super) fn hold(&mut self, holds: Holds, bench: &Bench) {
        self.holds = holds;
        let plain = bench.quantity(holds).map_or("", |quantity| quantity.unit);
        self.unit = heading::read_unit(&self.written_unit, plain)
            .filter(|_| !self.written_unit.is_empty())
            .unwrap_or_else(|| {
                if self.scaled {
                    plain
                } else {
                    bench.unit_of(holds)
                }
            });
    }

    /// Whether the column can hold what `holds` says, by the unit its
    /// heading gives.
    fn can_hold(&self, holds: Holds, bench: &Bench) -> bool {
        self.written_unit.is_empty()
            || bench.quantity(holds).is_some_and(|quantity| {
                heading::read_unit(&self.written_unit, quantity.unit).is_some()
            })
    }

    /// Whether the headings say the same of both columns' curves.
    fn is_alike(&self, other: &Self) -> bool {
        (self.holds, self.step, self.temperature) == (other.holds, other.step, other.temperature)
    }

    /// Whether nothing is written of the column but its numbers.
    fn is_bare(&self) -> bool {
        self.name.is_empty()
            && self.written_unit.is_empty()
            && self.step.is_none()
            && self.temperature.is_none()
    }
}

/// The curves a table gives a bench.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Given {
    pub(super) curves: Vec<GivenCurve>,
    /// The value the headings state for each of the bench's conditions.
    pub(super) conditions: Vec<Option<f64>>,
}

/// One curve of a table, its cells as they are written there.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct GivenCurve {
    /// Which of the bench's quantities it plots.
    pub(super) quantity: usize,
    /// The family value and the temperature it was drawn at, as a reader
    /// types them.
    pub(super) step: String,
    pub(super) temperature: String,
    pub(super) x_unit: &'static str,
    pub(super) y_unit: &'static str,
    pub(super) rows: Vec<Row>,
}

/// The columns of a table as a bench reads them.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Columns {
    pub(super) columns: Vec<Column>,
    /// The value the headings state for each of the bench's conditions.
    stated: Vec<Option<f64>>,
    /// The headings state one condition twice, differently.
    clash: Option<String>,
    /// How many columns the headings name as the bench's own axes.
    named: usize,
}

impl Columns {
    /// Read what each column of `table` holds off its heading, as `bench`
    /// draws it. A column whose heading says nothing takes its place: the
    /// first is the X axis and the next are the curves.
    pub(super) fn read(table: &Table, bench: &Bench) -> Self {
        let mut read = Self {
            stated: vec![None; bench.plots.conditions.len()],
            ..Self::default()
        };
        for (index, block) in table.blocks.iter().enumerate() {
            read.read_block(index, block, bench);
        }
        read
    }

    fn read_block(&mut self, index: usize, block: &Block, bench: &Bench) {
        let plots = &bench.plots;
        let headings = block
            .headings
            .iter()
            .map(|text| heading::read(text))
            .collect::<Vec<_>>();
        let titles = block
            .titles
            .iter()
            .flat_map(|title| heading::read(title).stated)
            .collect::<Vec<_>>();
        for stated in titles
            .iter()
            .chain(headings.iter().flat_map(|heading| &heading.stated))
        {
            self.state(stated, bench);
        }
        // A step or a temperature stated over the X column of a pair is its
        // curve's.
        let mut over_x: &[Stated] = &[];
        let mut has_x = headings
            .iter()
            .any(|heading| holds_x(heading, bench) && !heading.name.is_empty());
        let mut unnamed = 0;
        for (at, heading) in headings.iter().enumerate() {
            let named = plots
                .curves
                .iter()
                .position(|curve| names(&heading.name, *curve, bench.device));
            let holds = if holds_x(heading, bench) {
                self.named += usize::from(!heading::is_x_axis(&heading.name));
                Holds::X
            } else if let Some(curve) = named {
                self.named += 1;
                Holds::Curve(curve)
            } else if plots
                .step
                .is_some_and(|step| names(&heading.name, step, bench.device))
            {
                Holds::Step
            } else if bench.fixture.temperature_family()
                && names(&heading.name, TEMPERATURE, bench.device)
            {
                Holds::Temperature
            } else if !heading::is_opaque(&heading.name) {
                Holds::Undecided
            } else if !has_x {
                has_x = true;
                Holds::X
            } else if plots.curves.len() == 1 {
                Holds::Curve(0)
            } else if unnamed < plots.curves.len() {
                unnamed += 1;
                Holds::Curve(unnamed - 1)
            } else {
                Holds::Undecided
            };
            if holds == Holds::X {
                over_x = &heading.stated;
            }
            let stated = || heading.stated.iter().chain(over_x).chain(&titles);
            let step = plots.step.and_then(|step| {
                stated()
                    .find(|stated| {
                        if stated.name.is_empty() {
                            stated.is_in(step.unit)
                        } else {
                            names(&stated.name, step, bench.device)
                        }
                    })
                    .and_then(|stated| stated.value_in(step.unit))
                    .map(|value| bench.oriented(step, value))
            });
            let temperature = stated()
                .find(|stated| stated.is_temperature(bench.device))
                .and_then(|stated| stated.value_in(TEMPERATURE.unit));
            let written = block.headings[at].trim();
            let mut column = Column {
                block: index,
                at,
                title: if written.is_empty() {
                    format!("Column {}", at + 1)
                } else {
                    written.to_owned()
                },
                name: if heading::is_opaque(&heading.name) {
                    String::new()
                } else {
                    heading.name.clone()
                },
                written_unit: heading.unit.clone(),
                scaled: block
                    .rows
                    .iter()
                    .any(|row| states_a_scale(block.cell(row, at))),
                holds,
                unit: "",
                step,
                temperature,
            };
            column.hold(holds, bench);
            self.columns.push(column);
        }
    }

    /// Take `stated` in where it is one of the bench's conditions.
    fn state(&mut self, stated: &Stated, bench: &Bench) {
        for (held, quantity) in self.stated.iter_mut().zip(&bench.plots.conditions) {
            if !names(&stated.name, *quantity, bench.device) {
                continue;
            }
            let Some(value) = stated
                .value_in(quantity.unit)
                .map(|value| bench.oriented(*quantity, value))
            else {
                continue;
            };
            match *held {
                Some(first) if first != value => {
                    let name = bench.shown(*quantity);
                    let said = |value: f64| format!("{} {}", well(value), quantity.unit);
                    self.clash.get_or_insert_with(|| {
                        format!(
                            "The headings give {name} as {} and as {}, and these curves are drawn \
                             at one {name}. Paste the points taken at one of them.",
                            said(first),
                            said(value)
                        )
                    });
                }
                _ => *held = Some(value),
            }
        }
    }

    /// Whether every column is known for what it is, some of them by name.
    fn fits(&self) -> bool {
        self.named > 0
            && self
                .columns
                .iter()
                .all(|column| column.holds != Holds::Undecided)
    }

    /// Whether the table is two columns of numbers with nothing said of
    /// them.
    pub(super) fn are_bare(&self) -> bool {
        self.columns.len() == 2 && self.columns.iter().all(Column::is_bare)
    }

    /// Whether the headings tell the columns apart: none is left to the
    /// reader, and none of several was placed by its order alone.
    pub(super) fn stand(&self) -> bool {
        let blocks = self
            .columns
            .chunk_by(|left, right| left.block == right.block);
        blocks.into_iter().all(|columns| {
            let holding =
                |holds: fn(Holds) -> bool| columns.iter().filter(move |column| holds(column.holds));
            let curves = || holding(|holds| matches!(holds, Holds::Curve(_)));
            holding(|holds| holds == Holds::Undecided).next().is_none()
                && holding(|holds| holds == Holds::X).next().is_some()
                && curves().next().is_some()
                && (columns.len() == 2 || !curves().any(Column::is_bare))
                && !curves()
                    .any(|left| curves().any(|right| left.at < right.at && left.is_alike(right)))
        })
    }

    /// Give each column the headings leave undecided what it may hold: a
    /// quantity of the bench no column has yet where its unit allows, else
    /// nothing. A second column of one curve holds nothing either.
    pub(super) fn settle(&mut self, bench: &Bench) {
        for at in 0..self.columns.len() {
            let (before, rest) = self.columns.split_at(at);
            let column = &rest[0];
            let block = || {
                let held = before.iter().chain(rest);
                held.filter(|held| held.block == column.block)
            };
            let holds = match column.holds {
                Holds::Undecided => std::iter::once(Holds::X)
                    .chain((0..bench.plots.curves.len()).map(Holds::Curve))
                    .find(|holds| {
                        column.can_hold(*holds, bench) && block().all(|held| held.holds != *holds)
                    })
                    .unwrap_or(Holds::Unused),
                Holds::Curve(_)
                    if block().any(|held| held.at < column.at && held.is_alike(column)) =>
                {
                    Holds::Unused
                }
                _ => continue,
            };
            self.columns[at].hold(holds, bench);
        }
    }

    /// The curves the columns make of `table`, or what keeps them from
    /// making any.
    pub(super) fn given(&self, table: &Table, bench: &Bench) -> Result<Given, String> {
        self.check(table, bench)?;
        let mut curves = Vec::new();
        for (index, block) in table.blocks.iter().enumerate() {
            let columns = self
                .columns
                .iter()
                .filter(|column| column.block == index)
                .collect::<Vec<_>>();
            let mut told: Vec<(Holds, Option<f64>, Option<f64>)> = Vec::new();
            for column in &columns {
                let Holds::Curve(quantity) = column.holds else {
                    continue;
                };
                let this = (column.holds, column.step, column.temperature);
                curves.extend(read_curve(
                    block,
                    &columns,
                    column,
                    quantity,
                    told.contains(&this),
                    bench,
                )?);
                told.push(this);
            }
        }
        Ok(Given {
            curves,
            conditions: self.stated.clone(),
        })
    }

    /// Refuse columns the bench cannot make a curve of.
    fn check(&self, table: &Table, bench: &Bench) -> Result<(), String> {
        let x = bench.shown(bench.plots.x);
        let plotted = bench
            .plots
            .curves
            .iter()
            .map(|curve| bench.shown(*curve))
            .collect::<Vec<_>>();
        let plotted = match &plotted[..] {
            [rest @ .., last] if !rest.is_empty() => format!("{} or {last}", rest.join(", ")),
            _ => plotted.concat(),
        };
        if table.blocks.iter().any(|block| block.headings.len() < 2) {
            return Err(format!(
                "The points need two columns or more: {x}, and {plotted} against it."
            ));
        }
        let held =
            |wanted: fn(Holds) -> bool| self.columns.iter().any(|column| wanted(column.holds));
        if !held(|holds| holds == Holds::X) {
            return Err(format!("Choose which column holds {x}."));
        }
        if !held(|holds| matches!(holds, Holds::Curve(_))) {
            return Err(format!("Choose which column holds {plotted}."));
        }
        self.clash.clone().map_or(Ok(()), Err)
    }
}

fn holds_x(heading: &Heading, bench: &Bench) -> bool {
    heading::is_x_axis(&heading.name) || names(&heading.name, bench.plots.x, bench.device)
}

/// The bench of `device` whose plot the headings of `table` name: `current`
/// where they are its own or name none.
pub(super) fn bench_for(table: &Table, device: CurveDevice, current: Fixture) -> Fixture {
    std::iter::once(current)
        .chain(device.fixtures().iter().copied())
        .find(|fixture| Columns::read(table, &Bench::new(device, *fixture)).fits())
        .unwrap_or(current)
}

/// The curves `column` holds points of `quantity` for: one, or one for every
/// family value and temperature the other columns give its rows. Where an
/// `earlier` column says the same of its curve, what tells this one from it
/// is left for the reader to give.
fn read_curve(
    block: &Block,
    columns: &[&Column],
    column: &Column,
    quantity: usize,
    earlier: bool,
    bench: &Bench,
) -> Result<Vec<GivenCurve>, String> {
    let along = x_of(columns, column).ok_or_else(|| {
        format!(
            "Choose which column holds {} for \u{201c}{}\u{201d}.",
            bench.shown(bench.plots.x),
            column.title
        )
    })?;
    let holding = |holds: Holds| columns.iter().find(|column| column.holds == holds);
    let own = |row: &[String], holds: Holds, stated: &str| match holding(holds) {
        Some(held) => in_plain_unit(
            block.cell(row, held.at),
            held.unit,
            bench.quantity(holds).map_or("", |quantity| quantity.unit),
        ),
        None => stated.to_owned(),
    };
    let family = bench.plots.step.is_some();
    let step = column
        .step
        .filter(|_| !earlier)
        .map(well)
        .unwrap_or_default();
    let temperature = match column.temperature {
        _ if !bench.fixture.temperature_family() || (earlier && !family) => String::new(),
        stated => stated.map_or_else(|| ROOM.to_owned(), well),
    };
    let mut curves: Vec<GivenCurve> = Vec::new();
    for row in &block.rows {
        let x = block.cell(row, along.at);
        let y = block.cell(row, column.at);
        // A gap in one curve is fine where another takes the row.
        let taken = || {
            columns.iter().any(|other| {
                matches!(other.holds, Holds::Curve(_))
                    && x_of(columns, other).is_some_and(|x| x.at == along.at)
                    && !block.cell(row, other.at).is_empty()
            })
        };
        if y.is_empty() && (x.is_empty() || taken()) {
            continue;
        }
        let step = own(row, Holds::Step, &step);
        let temperature = own(row, Holds::Temperature, &temperature);
        let at = curves
            .iter()
            .position(|curve| curve.step == step && curve.temperature == temperature)
            .unwrap_or_else(|| {
                curves.push(GivenCurve {
                    quantity,
                    step,
                    temperature,
                    x_unit: along.unit,
                    y_unit: column.unit,
                    rows: Vec::new(),
                });
                curves.len() - 1
            });
        curves[at].rows.push([x.to_owned(), y.to_owned()]);
    }
    Ok(curves)
}

/// `typed`, given in `unit`, as a reader types it in the plain one; text that
/// is no number stays as it is.
fn in_plain_unit(typed: &str, unit: &str, plain_unit: &str) -> String {
    let scale = if states_a_scale(typed) {
        Some(1.0)
    } else {
        unit_scale(unit, plain_unit)
    };
    number(typed).zip(scale).map_or_else(
        || typed.to_owned(),
        |(value, scale)| well(plain(value * scale)),
    )
}

/// The X column of the curve in `column`: the nearest before it, else the
/// first after.
fn x_of<'a>(columns: &[&'a Column], column: &Column) -> Option<&'a Column> {
    let mut held = columns.iter().filter(|other| other.holds == Holds::X);
    held.clone()
        .rfind(|other| other.at < column.at)
        .or_else(|| held.next())
        .copied()
}

pub(super) fn condition(quantity: PlottedQuantity, value: f64) -> DatasheetCondition {
    DatasheetCondition {
        quantity: quantity.name.to_owned(),
        unit: quantity.unit.to_owned(),
        value,
    }
}

/// `value` as a reader types it into a well: with SPICE's scale letters
/// where they are shorter, and every figure it has.
pub(super) fn well(value: f64) -> String {
    const SCALES: [(f64, &str); 8] = [
        (1.0e9, "g"),
        (1.0e6, "meg"),
        (1.0e3, "k"),
        (1.0, ""),
        (1.0e-3, "m"),
        (1.0e-6, "u"),
        (1.0e-9, "n"),
        (1.0e-12, "p"),
    ];
    if (0.1..1.0e4).contains(&value.abs()) || value == 0.0 {
        return format!("{value}");
    }
    SCALES
        .iter()
        .find(|(scale, _)| value.abs() >= *scale)
        .map(|(scale, letter)| format!("{}{letter}", plain(value / scale)))
        .filter(|text| number(text).is_some_and(|read| plain(read) == plain(value)))
        .unwrap_or_else(|| format!("{value:e}"))
}

/// `value` as a cell of the table shows it, every figure it has.
pub(super) fn figures(value: f64) -> String {
    if value == 0.0 || (1.0e-4..1.0e7).contains(&value.abs()) {
        format!("{value}")
    } else {
        format!("{value:e}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::surfaces::workspace::datasheet::table;
    use rspice_simulation::model_curves::Polarity;

    const NPN: CurveDevice = CurveDevice::Bipolar(Polarity::N);

    /// What `text` gives the curves of an NPN transistor, on the bench its
    /// headings name, and whether they tell its columns apart.
    fn reading(text: &str, current: Fixture) -> (Fixture, bool, Result<Given, String>) {
        let table = table::read(text).unwrap_or_else(|refused| panic!("{text:?}: {refused}"));
        let bench = Bench::new(NPN, bench_for(&table, NPN, current));
        let mut columns = Columns::read(&table, &bench);
        let stand = columns.stand();
        columns.settle(&bench);
        (bench.fixture, stand, columns.given(&table, &bench))
    }

    fn given(text: &str, current: Fixture) -> Given {
        let (_, stand, given) = reading(text, current);
        assert!(stand, "{text:?} is told apart");
        given.unwrap_or_else(|refused| panic!("{text:?}: {refused}"))
    }

    #[test]
    fn a_gain_table_goes_to_the_gain_bench_with_its_bias_and_temperatures() {
        let text = "2N3904, VCE = 1 V\nIC (mA), hFE at 25 \u{b0}C, hFE at 125 \u{b0}C\n\
                    0.1, 40, 90\n10, 100, n/a\n100, 30,\n";
        let (fixture, stand, given) = reading(text, Fixture::BipolarOutput);
        assert_eq!((fixture, stand), (Fixture::BipolarGain, true));
        let given = given.unwrap();
        assert_eq!(given.conditions, [Some(1.0)]);
        let [room, hot] = &given.curves[..] else {
            panic!("{given:?}");
        };
        assert_eq!(room.rows, [["0.1", "40"], ["10", "100"], ["100", "30"]]);
        assert_eq!(hot.rows, [["0.1", "90"], ["10", "n/a"]]);
        assert_eq!((room.x_unit, hot.temperature.as_str()), ("mA", "125"));
    }

    #[test]
    fn unnamed_columns_are_the_axes_where_they_can_be_nothing_else() {
        let pair = given("1m 70\n10m 100", Fixture::BipolarGain);
        assert_eq!(pair.curves[0].rows[0], ["1m", "70"]);
        assert_eq!(
            (pair.curves[0].x_unit, pair.curves[0].temperature.as_str()),
            ("A", "25")
        );
        let pairs = given(
            "25 \u{b0}C,,125 \u{b0}C,\nX,Y,X,Y\n0.1,40,0.2,90\n1,70,,\n",
            Fixture::BipolarGain,
        );
        assert_eq!(pairs.curves.len(), 2);
        assert_eq!(pairs.curves[1].rows, [["0.2", "90"]]);
        assert_eq!(pairs.curves[1].temperature, "125");
        for unclear in [
            "0.1 40 90\n1 70 110",
            "Collector current (mA), Typical, Maximum\n0.1, 152, 300",
            "IC (mA), hFE, hFE\n1, 70, 80",
        ] {
            let (_, stand, given) = reading(unclear, Fixture::BipolarGain);
            assert!(!stand, "{unclear:?}");
            // What is offered is the first of them as the curve.
            assert_eq!(given.unwrap().curves.len(), 1, "{unclear:?}");
        }
    }

    #[test]
    fn a_familys_steps_are_read_from_headings_or_from_a_column() {
        let headed = "VCE (V)\t20 \u{b5}A\t40 \u{b5}A\n1\t2\t4\n5\t2.2\t4.4\n";
        let column = "IB (uA),VCE (V),IC\n20,1,2\n20,5,2.2\n40,1,4\n40,5,4.4";
        for text in [headed, column] {
            let given = given(text, Fixture::BipolarOutput);
            let steps = given.curves.iter().map(|curve| curve.step.as_str());
            assert_eq!(steps.collect::<Vec<_>>(), ["20u", "40u"]);
            assert_eq!(given.curves[1].rows, [["1", "4"], ["5", "4.4"]]);
        }
    }

    #[test]
    fn what_cannot_be_placed_is_said() {
        let refused = |text: &str| reading(text, Fixture::BipolarGain).2.unwrap_err();
        assert_eq!(
            refused("IC (mA), fT (MHz)\n1, 200\n10, 300"),
            "Choose which column holds hFE."
        );
        assert_eq!(
            refused("1\n2"),
            "The points need two columns or more: IC, and hFE against it."
        );
        assert_eq!(
            refused("IC (mA), hFE at VCE = 1 V and 25 C, hFE at VCE = 5 V and 125 C\n1, 70, 80"),
            "The headings give VCE as 1 V and as 5 V, and these curves are drawn at one VCE. \
             Paste the points taken at one of them."
        );
    }
}
