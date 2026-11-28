//! An axis's values, kept as they were written.
//!
//! An axis holds a list of values or one range: a start and a stop with a
//! step between points, a count of points, or a number of points in each
//! decade. The field shows the form as it was written; the run reads the
//! points it expands to. Every number is read the way a variable's value is
//! read, through [`read_number`], so `1kohm` means the same on both pages.

use serde::{Deserialize, Serialize};

use super::{PROCESS_SECTIONS, RunSetDimensionKind, process_section_index};
use crate::design_variable_quantity::{DesignVariableQuantity, NumberRefusal, read_number};

/// How the values field is written, stated wherever its text does not read.
pub const VALUES_SYNTAX: &str = "Write the values separated by commas or new lines, or one \
     range: start:stop:step, start:stop:n=COUNT or start:stop:POINTS/dec (for example \
     1p:100p:5/dec).";

/// The most points one range may expand to. A decode guard rather than a
/// limit on a run: each point runs at least one simulation, so no run on any
/// machine reaches it, and a damaged or mistyped range ("0:1:1f") is refused
/// before its points are held in memory.
const RANGE_POINT_GUARD: usize = 1 << 22;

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
        let Some(first) = entries.first() else {
            return Err(format!("An axis needs at least one value. {VALUES_SYNTAX}"));
        };
        if !entries.iter().any(|entry| entry.contains(':')) {
            for entry in &entries {
                read_value(entry, kind)?;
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
        written.expand(kind)?;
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

    /// Each point as it is named and the number the run reads for it, in
    /// order. A listed value that does not read keeps its text and has no
    /// number; a range that does not expand says why.
    pub fn expand(&self, kind: RunSetDimensionKind) -> Result<Vec<(String, Option<f64>)>, String> {
        match self {
            Self::List { values } => Ok(values
                .iter()
                .map(|value| (value.clone(), read_value(value, kind).ok()))
                .collect()),
            Self::Range {
                start,
                stop,
                spacing,
            } => {
                let quantity = quantity_of(kind).ok_or_else(|| {
                    format!(
                        "{} values are listed one by one, not as a range.",
                        kind.default_name()
                    )
                })?;
                let first = read_value(start, kind)?;
                let last = read_value(stop, kind)?;
                let points = match spacing {
                    RangeSpacing::Step { step } => {
                        let step = read_number(step, quantity)
                            .map_err(|refusal| refused(step, &refusal))?;
                        stepped(first, last, step)?
                    }
                    RangeSpacing::Count { count } => counted(first, last, *count)?,
                    RangeSpacing::PerDecade { points } => per_decade(first, last, *points)?,
                };
                Ok(points
                    .into_iter()
                    .map(|value| (crate::options::format_si_value(value), Some(value)))
                    .collect())
            }
        }
    }
}

/// One value of an axis of `kind`, as the run reads it, or why it does not
/// read.
pub fn read_value(text: &str, kind: RunSetDimensionKind) -> Result<f64, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("An empty value is not a value.".to_owned());
    }
    match kind {
        RunSetDimensionKind::ProcessSection => process_section_index(text)
            .map(|index| index as f64)
            .ok_or_else(|| {
                format!(
                    "{text} is not a process section; write one of {}.",
                    PROCESS_SECTIONS.join(", ")
                )
            }),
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
        RunSetDimensionKind::Parameter | RunSetDimensionKind::Source => {
            read_number(text, DesignVariableQuantity::Dimensionless)
                .map_err(|refusal| refused(text, &refusal))
        }
        RunSetDimensionKind::Frequency | RunSetDimensionKind::Time => {
            let value = read_number(text, DesignVariableQuantity::Dimensionless)
                .map_err(|refusal| refused(text, &refusal))?;
            if value > 0.0 {
                Ok(value)
            } else {
                Err(format!("{text} is not a positive quantity."))
            }
        }
        RunSetDimensionKind::Seed => text
            .parse::<u64>()
            .ok()
            .filter(|value| *value <= (1_u64 << 53))
            .map(|value| value as f64)
            .ok_or_else(|| format!("{text} is not a whole number.")),
        RunSetDimensionKind::Sample => text
            .parse::<u64>()
            .ok()
            .filter(|value| *value > 0 && *value <= (1_u64 << 53))
            .map(|value| value as f64)
            .ok_or_else(|| format!("{text} is not a positive whole number.")),
        RunSetDimensionKind::Model
        | RunSetDimensionKind::AnalysisSelection
        | RunSetDimensionKind::DigitalConfiguration
        | RunSetDimensionKind::ExternalDataset => Ok(0.0),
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
        | RunSetDimensionKind::Frequency
        | RunSetDimensionKind::Time => Some(DesignVariableQuantity::Dimensionless),
        RunSetDimensionKind::ProcessSection
        | RunSetDimensionKind::Model
        | RunSetDimensionKind::Seed
        | RunSetDimensionKind::Sample
        | RunSetDimensionKind::AnalysisSelection
        | RunSetDimensionKind::DigitalConfiguration
        | RunSetDimensionKind::ExternalDataset => None,
    }
}

fn refused(text: &str, refusal: &NumberRefusal) -> String {
    match refusal {
        NumberRefusal::Unit(reason) => format!("{text}: {reason}."),
        NumberRefusal::NamesVariable => {
            format!("{text} is not a number; an axis value cannot name a variable.")
        }
        NumberRefusal::Unreadable(reason) => {
            format!("{text} is not a number ({reason}). {VALUES_SYNTAX}")
        }
    }
}

fn whole_number(text: &str, range: &str) -> Result<usize, String> {
    text.trim()
        .parse::<usize>()
        .ok()
        .filter(|count| *count > 0)
        .ok_or_else(|| format!("{range} needs a whole number of points. {VALUES_SYNTAX}"))
}

/// How many points a range of `intervals` steps holds, refusing one past the
/// guard before anything is held.
fn point_count(intervals: f64) -> Result<usize, String> {
    // A whole number of steps computed in floating point lands a hair either
    // side of the integer; the stop is a point when it is that close.
    let whole = (intervals * (1.0 + 1e-9)).floor();
    if !whole.is_finite() {
        return Err("This range never ends; widen its spacing.".to_owned());
    }
    if whole + 1.0 > RANGE_POINT_GUARD as f64 {
        return Err(format!(
            "This range makes {:.0} points; widen its spacing.",
            whole + 1.0
        ));
    }
    Ok(whole as usize + 1)
}

/// `value` to the twelve significant digits a step can carry, so `0.9` plus
/// two steps of `0.1` is `1.1` rather than the double beside it.
fn tidy(value: f64) -> f64 {
    format!("{value:.11e}").parse().unwrap_or(value)
}

fn stepped(first: f64, last: f64, step: f64) -> Result<Vec<f64>, String> {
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
    let count = point_count(span / step)?;
    Ok((0..count)
        .map(|index| {
            let value = tidy(first + step * index as f64);
            if (value - last).abs() <= step.abs() * 1e-9 {
                last
            } else {
                value
            }
        })
        .collect())
}

fn counted(first: f64, last: f64, count: usize) -> Result<Vec<f64>, String> {
    point_count(count.saturating_sub(1) as f64)?;
    if count == 1 {
        return Ok(vec![first]);
    }
    let step = (last - first) / (count - 1) as f64;
    Ok((0..count)
        .map(|index| {
            if index + 1 == count {
                last
            } else {
                tidy(first + step * index as f64)
            }
        })
        .collect())
}

fn per_decade(first: f64, last: f64, points: usize) -> Result<Vec<f64>, String> {
    if first == 0.0 || last == 0.0 || first.signum() != last.signum() {
        return Err(format!(
            "Points per decade run between two numbers of one sign, neither zero; {} to {} is not one.",
            crate::options::format_si_value(first),
            crate::options::format_si_value(last)
        ));
    }
    let decades = (last / first).log10();
    let count = point_count(decades.abs() * points as f64)?;
    let direction = decades.signum();
    Ok((0..count)
        .map(|index| {
            let value = tidy(first * 10f64.powf(direction * index as f64 / points as f64));
            if (value - last).abs() <= last.abs() * 1e-9 {
                last
            } else {
                value
            }
        })
        .collect())
}
