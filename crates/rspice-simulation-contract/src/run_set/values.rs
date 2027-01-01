//! An axis's values, kept as they were written.
//!
//! An axis holds a list of values or one range: a start and a stop with a
//! step between points, a count of points, or a number of points in each
//! decade. The field shows the form as it was written; the run reads the
//! points it expands to. Every number is read the way a variable's value is
//! read, through [`read_number`], so `1kohm` means the same on both pages.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use rspice_vocabulary::quantity::{QuantityPresentationPolicy, StatedUnit, UiNumberLocale};
use serde::{Deserialize, Serialize};

use super::RunSetDimensionKind;
use crate::design_variable_quantity::{
    DesignVariableQuantity, NumberRefusal, quantity_written, read_number, typed_quantity,
    typed_text,
};

/// How the values field is written, stated wherever its text does not read.
pub const VALUES_SYNTAX: &str = "Write the values separated by commas or new lines, or one \
     range: start:stop:step, start:stop:n=COUNT or start:stop:POINTS/dec (for example \
     1p:100p:5/dec).";

/// An axis's values as they were written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "form", rename_all = "kebab-case")]
pub enum WrittenValues {
    /// Each value, as written.
    List { values: Vec<String> },
    /// From `start` to `stop`, both as written, spaced as `spacing` says.
    Range {
        start: String,
        stop: String,
        spacing: RangeSpacing,
    },
}

/// How the points of a range are spaced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "kebab-case")]
pub enum RangeSpacing {
    /// A fixed step between points, as written. The stop is a point when a
    /// whole number of steps reaches it.
    Step { step: String },
    /// This many points, evenly spaced, the start and the stop included.
    Count { count: usize },
    /// This many points in each decade, from the start.
    PerDecade { points: usize },
}

impl WrittenValues {
    /// The values `text` writes for an axis of `kind`, or why it writes none.
    pub fn parse(text: &str, kind: RunSetDimensionKind) -> Result<Self, String> {
        let entries: Vec<&str> = text
            .split(['\n', ',', ';', '\t'])
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .collect();
        // A model file's row with no value written reads the test's own choice.
        if entries.is_empty() && kind == RunSetDimensionKind::ModelSection {
            return Ok(Self::List { values: Vec::new() });
        }
        let Some(first) = entries.first() else {
            return Err(format!("An axis needs at least one value. {VALUES_SYNTAX}"));
        };
        if kind == RunSetDimensionKind::ModelSection
            || !entries.iter().any(|entry| entry.contains(':'))
        {
            for entry in &entries {
                read_point(entry, kind)?;
            }
            return Ok(Self::List {
                values: entries.iter().map(|entry| (*entry).to_owned()).collect(),
            });
        }
        if entries.len() > 1 {
            return Err(format!(
                "A range stands alone in the field. {VALUES_SYNTAX}"
            ));
        }
        if quantity_of(kind).is_none() {
            return Err(format!(
                "{} values are listed one by one, not as a range.",
                kind.default_name()
            ));
        }
        let parts: Vec<&str> = first.split(':').map(str::trim).collect();
        let [start, stop, spacing] = parts[..] else {
            return Err(format!("{first} is not a range. {VALUES_SYNTAX}"));
        };
        let spacing = if let Some(count) = spacing
            .strip_prefix(['n', 'N'])
            .and_then(|rest| rest.trim_start().strip_prefix('='))
        {
            RangeSpacing::Count {
                count: whole_number(count, first)?,
            }
        } else if let Some(points) = spacing
            .len()
            .checked_sub(4)
            .filter(|split| spacing.is_char_boundary(*split))
            .filter(|split| spacing[*split..].eq_ignore_ascii_case("/dec"))
            .map(|split| &spacing[..split])
        {
            RangeSpacing::PerDecade {
                points: whole_number(points, first)?,
            }
        } else {
            RangeSpacing::Step {
                step: spacing.to_owned(),
            }
        };
        let written = Self::Range {
            start: start.to_owned(),
            stop: stop.to_owned(),
            spacing,
        };
        // Read and counted, never expanded: how many points it may make is
        // the machine's to say, before any of them is held.
        written.count(kind)?;
        Ok(written)
    }

    /// The form the values field shows: one value a line, or the range.
    #[must_use]
    pub fn text(&self) -> String {
        match self {
            Self::List { values } => values.join("\n"),
            Self::Range {
                start,
                stop,
                spacing,
            } => {
                let spacing = match spacing {
                    RangeSpacing::Step { step } => step.clone(),
                    RangeSpacing::Count { count } => format!("n={count}"),
                    RangeSpacing::PerDecade { points } => format!("{points}/dec"),
                };
                format!("{start}:{stop}:{spacing}")
            }
        }
    }

    /// Why a unit written on these values disagrees with `quantity`, the one
    /// the axis's target carries, saying what the target `takes` ("the
    /// variable RLOAD takes a resistance"); `None` when every unit written
    /// agrees. A value written without a unit always agrees.
    #[must_use]
    pub fn disagreement(&self, quantity: DesignVariableQuantity, takes: &str) -> Option<String> {
        let texts: Vec<&str> = match self {
            Self::List { values } => values.iter().map(String::as_str).collect(),
            Self::Range {
                start,
                stop,
                spacing,
            } => {
                let mut texts = vec![start.as_str(), stop.as_str()];
                if let RangeSpacing::Step { step } = spacing {
                    texts.push(step.as_str());
                }
                texts
            }
        };
        texts.into_iter().find_map(|text| {
            quantity_written(text)
                .filter(|written| *written != quantity)
                .map(|written| format!("{} is {}; {takes}.", text.trim(), written.noun()))
        })
    }

    /// The first value these values make twice, said as a reason, or `None`
    /// when each is made once. A list is passed over once, each value read
    /// as the run reads it, so `1k` and `1000` are one value. A range is
    /// read, never expanded: its points step away from one another, and only
    /// points counted between two ends of one value repeat it.
    #[must_use]
    pub fn repeat(&self, kind: RunSetDimensionKind) -> Option<String> {
        match self {
            // A set of sections is one value however it is spelled:
            // `ff+typical` and `typical + FF` read the same sections.
            Self::List { values } if kind == RunSetDimensionKind::ModelSection => {
                let mut seen: Vec<(Vec<String>, &str)> = Vec::with_capacity(values.len());
                values.iter().find_map(|value| {
                    let later = value.trim();
                    let mut set = section_names(later).ok()?;
                    for name in &mut set {
                        name.make_ascii_lowercase();
                    }
                    set.sort();
                    set.dedup();
                    match seen.iter().find(|(held, _)| *held == set) {
                        None => {
                            seen.push((set, later));
                            None
                        }
                        Some((_, earlier)) if *earlier == later => {
                            Some(format!("{later} is written twice; write each value once."))
                        }
                        Some((_, earlier)) => Some(format!(
                            "{earlier} and {later} are the same sections; write each value once."
                        )),
                    }
                })
            }
            Self::List { values } => {
                let mut seen: HashMap<u64, &str> = HashMap::with_capacity(values.len());
                values.iter().find_map(|value| {
                    let later = value.trim();
                    let number = read_value(later, kind).ok()?;
                    // `-0` and `0` are one value.
                    let number = if number == 0.0 { 0.0 } else { number };
                    match seen.entry(number.to_bits()) {
                        Entry::Vacant(slot) => {
                            slot.insert(later);
                            None
                        }
                        Entry::Occupied(earlier) if *earlier.get() == later => {
                            Some(format!("{later} is written twice; write each value once."))
                        }
                        Entry::Occupied(earlier) => Some(format!(
                            "{} and {later} are the same value; write each value once.",
                            earlier.get()
                        )),
                    }
                })
            }
            Self::Range {
                spacing: RangeSpacing::Count { count },
                ..
            } if *count > 1 => {
                let range = self.read_range(kind).ok()?;
                (range.first == range.last).then(|| {
                    format!(
                        "{} makes {count} points of one value; write the value once, or widen \
                         the range.",
                        self.text()
                    )
                })
            }
            Self::Range { .. } => None,
        }
    }

    /// Whether these are no values of an axis of `kind`'s own: a model file's
    /// row left empty, whose one point reads the sections the test chooses.
    #[must_use]
    pub fn follows_test(&self, kind: RunSetDimensionKind) -> bool {
        kind == RunSetDimensionKind::ModelSection
            && matches!(self, Self::List { values } if values.is_empty())
    }

    /// How many points these values make, reckoned from the values as
    /// written and never by holding them: a range of a billion points is
    /// counted as quickly as one of three. A range that does not read says
    /// why.
    pub fn count(&self, kind: RunSetDimensionKind) -> Result<f64, String> {
        match self {
            Self::List { .. } if self.follows_test(kind) => Ok(1.0),
            Self::List { values } => Ok(values.len() as f64),
            Self::Range { .. } => Ok(self.read_range(kind)?.count),
        }
    }

    /// Each point as it is named and the number the run reads for it, in
    /// order. A listed value that does not read keeps its text and has no
    /// number; a range that does not expand says why. Whoever expands a
    /// range has asked the machine whether it holds its [`Self::count`]
    /// first; a range it cannot hold at all is refused here rather than
    /// expanded.
    pub fn expand(&self, kind: RunSetDimensionKind) -> Result<Vec<(String, Option<f64>)>, String> {
        match self {
            Self::List { .. } if self.follows_test(kind) => Ok(vec![(String::new(), None)]),
            Self::List { values } => Ok(values
                .iter()
                .map(|value| {
                    let number = (kind != RunSetDimensionKind::ModelSection)
                        .then(|| read_value(value, kind).ok())
                        .flatten();
                    (value.clone(), number)
                })
                .collect()),
            Self::Range { .. } => {
                let range = self.read_range(kind)?;
                let count = range.count;
                let cannot_hold = || {
                    format!("This range makes {count:.0} points, more than this computer can hold.")
                };
                if count > usize::MAX as f64 {
                    return Err(cannot_hold());
                }
                let count = count as usize;
                let mut points = Vec::new();
                points.try_reserve_exact(count).map_err(|_| cannot_hold())?;
                points.extend((0..count).map(|index| {
                    let value = range.point(index);
                    (crate::options::format_si_value(value), Some(value))
                }));
                Ok(points)
            }
        }
    }

    /// The range these values write, read: its ends, its spacing and how
    /// many points it makes.
    fn read_range(&self, kind: RunSetDimensionKind) -> Result<ReadRange, String> {
        let Self::Range {
            start,
            stop,
            spacing,
        } = self
        else {
            unreachable!("only a range is read as one");
        };
        let quantity = quantity_of(kind).ok_or_else(|| {
            format!(
                "{} values are listed one by one, not as a range.",
                kind.default_name()
            )
        })?;
        let first = read_value(start, kind)?;
        let last = read_value(stop, kind)?;
        match spacing {
            RangeSpacing::Step { step } => {
                let step =
                    read_number(step, quantity).map_err(|refusal| refused(step, &refusal))?;
                stepped(first, last, step)
            }
            RangeSpacing::Count { count } => Ok(counted(first, last, *count)),
            RangeSpacing::PerDecade { points } => per_decade(first, last, *points),
        }
    }
}

/// A range read from what was written: where each point lies and how many
/// there are.
struct ReadRange {
    first: f64,
    last: f64,
    spacing: ReadSpacing,
    count: f64,
}

enum ReadSpacing {
    /// This far from one point to the next; the stop is a point when a
    /// whole number of steps reaches it.
    Step(f64),
    /// Evenly spaced, the start and the stop included.
    Count,
    /// This many points in each decade, up or down as `direction` says.
    PerDecade { points: usize, direction: f64 },
}

impl ReadRange {
    /// The point at `index`.
    fn point(&self, index: usize) -> f64 {
        match self.spacing {
            ReadSpacing::Step(step) => {
                let value = tidy(self.first + step * index as f64);
                if (value - self.last).abs() <= step.abs() * 1e-9 {
                    self.last
                } else {
                    value
                }
            }
            ReadSpacing::Count => {
                if self.count <= 1.0 {
                    self.first
                } else if index + 1 == self.count as usize {
                    self.last
                } else {
                    let step = (self.last - self.first) / (self.count - 1.0);
                    tidy(self.first + step * index as f64)
                }
            }
            ReadSpacing::PerDecade { points, direction } => {
                let value = tidy(self.first * 10f64.powf(direction * index as f64 / points as f64));
                if (value - self.last).abs() <= self.last.abs() * 1e-9 {
                    self.last
                } else {
                    value
                }
            }
        }
    }
}

/// The sections one value of a model file's row names, as written, or none
/// where `kind` is another row's or the value does not read.
#[must_use]
pub fn read_sections(text: &str, kind: RunSetDimensionKind) -> Vec<String> {
    if kind == RunSetDimensionKind::ModelSection {
        section_names(text).unwrap_or_default()
    } else {
        Vec::new()
    }
}

/// Whether one value of an axis of `kind` reads, or why it does not: to a
/// number, or, on a model file's row, to the sections it names.
pub fn read_point(text: &str, kind: RunSetDimensionKind) -> Result<(), String> {
    if kind == RunSetDimensionKind::ModelSection {
        section_names(text).map(|_| ())
    } else {
        read_value(text, kind).map(|_| ())
    }
}

/// The sections `text` names: one name, or several joined by `+`, commas or
/// spaces (`typical + bjt_typical`), each once.
fn section_names(text: &str) -> Result<Vec<String>, String> {
    let mut names: Vec<String> = Vec::new();
    for name in text
        .split(|character: char| {
            character == '+' || character == ',' || character == ';' || character.is_whitespace()
        })
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        if name
            .chars()
            .any(|character| matches!(character, '"' | '\'') || character.is_control())
        {
            return Err(format!("{name} is not a section name."));
        }
        if !names.iter().any(|held| held.eq_ignore_ascii_case(name)) {
            names.push(name.to_owned());
        }
    }
    if names.is_empty() {
        return Err("An empty value is not a value.".to_owned());
    }
    Ok(names)
}

/// One value of an axis of `kind`, as the run reads it, or why it does not
/// read. A model file's row reads to names, never to a number.
pub fn read_value(text: &str, kind: RunSetDimensionKind) -> Result<f64, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("An empty value is not a value.".to_owned());
    }
    match kind {
        RunSetDimensionKind::ModelSection => Err(format!("{text} names a section, not a number.")),
        RunSetDimensionKind::Temperature => {
            let value = read_number(text, DesignVariableQuantity::Temperature)
                .map_err(|refusal| refused(text, &refusal))?;
            if value > -273.15 {
                Ok(value)
            } else {
                Err(format!("{text} is below absolute zero."))
            }
        }
        RunSetDimensionKind::Supply => {
            let value = read_number(text, DesignVariableQuantity::Voltage)
                .map_err(|refusal| refused(text, &refusal))?;
            if value > 0.0 {
                Ok(value)
            } else {
                Err(format!("{text} is not a positive supply voltage."))
            }
        }
        // Units are optional here; one that is written is read as its own
        // quantity reads it, so the prefix before it is SI's (`1 MΩ` is a
        // million), and [`WrittenValues::disagreement`] holds it to the
        // quantity the axis's target carries.
        RunSetDimensionKind::Parameter
        | RunSetDimensionKind::Source
        | RunSetDimensionKind::InstanceParameter => read_number(
            text,
            quantity_written(text).unwrap_or(DesignVariableQuantity::Dimensionless),
        )
        .map_err(|refusal| refused(text, &refusal)),
    }
}

/// One value typed on an axis of `kind`, as the axis holds it: a number as a
/// netlist spells it. A variable's, a source's or a part's keeps the unit it
/// was typed with, which [`WrittenValues::disagreement`] holds to the
/// quantity the axis sets. Text that is no number stays, for the axis to
/// refuse.
///
/// # Errors
///
/// How to write a number that can be read in two ways, or that has the unit
/// of another quantity.
pub fn typed_value(
    typed: &str,
    kind: RunSetDimensionKind,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) -> Result<String, String> {
    match kind {
        RunSetDimensionKind::ModelSection => Ok(typed.trim().to_owned()),
        RunSetDimensionKind::Temperature => {
            typed_quantity(typed, StatedUnit::of("\u{b0}C"), policy, locale)
        }
        RunSetDimensionKind::Supply => typed_quantity(typed, StatedUnit::of("V"), policy, locale),
        RunSetDimensionKind::Parameter
        | RunSetDimensionKind::Source
        | RunSetDimensionKind::InstanceParameter => {
            let quantity = quantity_written(typed);
            let text = typed_text(
                typed,
                quantity.unwrap_or(DesignVariableQuantity::Dimensionless),
                policy,
                locale,
            )?;
            Ok(match quantity {
                Some(quantity) if quantity_written(&text).is_none() => {
                    format!("{text}{}", quantity.symbol())
                }
                _ => text,
            })
        }
    }
}

/// The step typed for a range of an axis of `kind`, as [`typed_value`] writes
/// a value of it. A step of five kelvins is one of five degrees Celsius.
///
/// # Errors
///
/// As [`typed_value`].
pub fn typed_step(
    typed: &str,
    kind: RunSetDimensionKind,
    policy: QuantityPresentationPolicy,
    locale: UiNumberLocale,
) -> Result<String, String> {
    if kind == RunSetDimensionKind::Temperature {
        typed_quantity(typed, StatedUnit::difference_in("\u{b0}C"), policy, locale)
    } else {
        typed_value(typed, kind, policy, locale)
    }
}

/// The quantity an axis of `kind` reads its numbers as; `None` for an axis
/// whose values are names.
const fn quantity_of(kind: RunSetDimensionKind) -> Option<DesignVariableQuantity> {
    match kind {
        RunSetDimensionKind::Temperature => Some(DesignVariableQuantity::Temperature),
        RunSetDimensionKind::Supply => Some(DesignVariableQuantity::Voltage),
        RunSetDimensionKind::Parameter
        | RunSetDimensionKind::Source
        | RunSetDimensionKind::InstanceParameter => Some(DesignVariableQuantity::Dimensionless),
        RunSetDimensionKind::ModelSection => None,
    }
}

fn refused(text: &str, refusal: &NumberRefusal) -> String {
    match refusal {
        NumberRefusal::Unit(reason) => format!("{text}: {reason}."),
        NumberRefusal::NamesVariable => {
            format!("{text} is not a number; an axis value cannot name a variable.")
        }
        NumberRefusal::Unreadable(None) => format!("{text} is not a number."),
        NumberRefusal::Unreadable(Some(hint)) => format!("{text} is not a number; {hint}"),
    }
}

fn whole_number(text: &str, range: &str) -> Result<usize, String> {
    text.trim()
        .parse::<usize>()
        .ok()
        .filter(|count| *count > 0)
        .ok_or_else(|| format!("{range} needs a whole number of points. {VALUES_SYNTAX}"))
}

/// How many points a range of `intervals` steps holds, counted rather than
/// held, however many that is.
fn point_count(intervals: f64) -> Result<f64, String> {
    // A whole number of steps computed in floating point lands a hair either
    // side of the integer; the stop is a point when it is that close.
    let nearest = intervals.round();
    let whole = if (intervals - nearest).abs() <= nearest.max(1.0) * 1e-9 {
        nearest
    } else {
        intervals.floor()
    };
    if !whole.is_finite() {
        return Err("This range never ends; widen its spacing.".to_owned());
    }
    Ok(whole + 1.0)
}

/// `value` to the twelve significant digits a step can carry, so `0.9` plus
/// two steps of `0.1` is `1.1` rather than the double beside it.
pub(super) fn tidy(value: f64) -> f64 {
    format!("{value:.11e}").parse().unwrap_or(value)
}

fn stepped(first: f64, last: f64, step: f64) -> Result<ReadRange, String> {
    if !step.is_finite() || step == 0.0 {
        return Err("A range's step cannot be zero.".to_owned());
    }
    let span = last - first;
    if span != 0.0 && span.signum() != step.signum() {
        return Err(format!(
            "A step of {} never reaches {} from {}.",
            crate::options::format_si_value(step),
            crate::options::format_si_value(last),
            crate::options::format_si_value(first)
        ));
    }
    Ok(ReadRange {
        first,
        last,
        spacing: ReadSpacing::Step(step),
        count: point_count(span / step)?,
    })
}

fn counted(first: f64, last: f64, count: usize) -> ReadRange {
    ReadRange {
        first,
        last,
        spacing: ReadSpacing::Count,
        count: count as f64,
    }
}

fn per_decade(first: f64, last: f64, points: usize) -> Result<ReadRange, String> {
    if first == 0.0 || last == 0.0 || first.signum() != last.signum() {
        return Err(format!(
            "Points per decade run between two numbers of one sign, neither zero; {} to {} is not one.",
            crate::options::format_si_value(first),
            crate::options::format_si_value(last)
        ));
    }
    let decades = (last / first).log10();
    Ok(ReadRange {
        first,
        last,
        spacing: ReadSpacing::PerDecade {
            points,
            direction: decades.signum(),
        },
        count: point_count(decades.abs() * points as f64)?,
    })
}
