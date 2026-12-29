//! Compact coordinates for table-driven frequency results.
use super::measure_signals::MeasureParameterSeries;
use super::{AcResult, NoiseResult};
use crate::{ModelFinish, Value};

/// Resolved meaning of a frequency-table column. Declared parameters take
/// precedence over identically named devices; names here are canonical uppercase.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(
    tag = "kind",
    content = "target",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum FrequencyDataTarget {
    Frequency,
    Parameter(String),
    DeviceParameter {
        device_name: String,
        parameter_name: String,
    },
}

impl FrequencyDataTarget {
    /// Physical coordinate unit; ordinary parameter/device bindings state no unit.
    pub fn unit(&self) -> crate::signal_unit::SignalUnit {
        use crate::signal_unit::SignalUnit;
        match self {
            Self::Frequency => SignalUnit::Hertz,
            Self::Parameter(name) if name == "TEMP" => SignalUnit::Custom("degC".into()),
            _ => SignalUnit::Unspecified,
        }
    }
}

/// An authored column and its values aligned with the returned analysis points.
#[derive(Debug, Clone, PartialEq)]
pub struct FrequencyDataColumn {
    pub name: String,
    pub target: FrequencyDataTarget,
    pub values: Vec<Value>,
}

/// One table run, retaining source order even for repeated or decreasing frequencies.
///
/// Coordinates contain only accepted rows. A model-requested finish may return a
/// prefix, identified by `finish` and `requested_rows`; cancellation and failures
/// return an error instead of publishing a partial table. No row netlists are held.
#[derive(Debug, Clone)]
pub struct FrequencyDataResult<T> {
    pub table_name: String,
    pub columns: Vec<FrequencyDataColumn>,
    pub points: Vec<T>,
    /// Resolved parameter changes, without retaining a netlist for each row.
    pub(crate) parameters: MeasureParameterSeries,
    pub requested_rows: usize,
    pub finish: Option<ModelFinish>,
}

impl<T> FrequencyDataResult<T> {
    fn value_count(&self, count: impl Fn(&T) -> usize) -> usize {
        self.points.iter().fold(
            self.columns
                .iter()
                .fold(self.parameters.retained_value_count(), |n, c| {
                    n.saturating_add(c.values.len())
                }),
            |n, point| n.saturating_add(count(point)),
        )
    }
}

impl FrequencyDataResult<AcResult> {
    /// Numeric storage, counting each complex component and table coordinate.
    pub fn retained_value_count(&self) -> usize {
        self.value_count(AcResult::retained_value_count)
    }
}

impl FrequencyDataResult<NoiseResult> {
    /// A band integral needs a rising frequency axis at one operating
    /// condition. A DATA table may instead describe unrelated rows.
    pub fn supports_band_integration(&self) -> bool {
        self.points.len() >= 2
            && self
                .points
                .windows(2)
                .all(|pair| pair[1].frequency > pair[0].frequency)
            && self.columns.iter().all(|column| {
                column.target == FrequencyDataTarget::Frequency
                    || column.values.windows(2).all(|pair| pair[0] == pair[1])
            })
    }

    /// Numeric storage, including spectra, contributions and table coordinates.
    pub fn retained_value_count(&self) -> usize {
        self.value_count(NoiseResult::retained_value_count)
    }
}
