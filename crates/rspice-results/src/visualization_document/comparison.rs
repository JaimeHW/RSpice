//! Comparing two signals, and the progressive operations that carry the work.
//!
//! A comparison is only meaningful if both sides agree on how rows were
//! aligned, so the execution contract records the alignment, interpolation,
//! resampling, extrapolation, and precision policies that produced a receipt
//! rather than leaving them implicit. A progressive operation reports its own
//! state, so a comparison still running is never read as one that concluded.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NumericTolerance {
    pub absolute: f64,
    pub relative: f64,
}

impl NumericTolerance {
    pub fn new(absolute: f64, relative: f64) -> Result<Self, VisualizationError> {
        if !absolute.is_finite() || absolute < 0.0 || !relative.is_finite() || relative < 0.0 {
            return Err(VisualizationError::InvalidValue {
                field: "comparison.tolerance",
                message: "absolute and relative tolerances must be finite and non-negative"
                    .to_owned(),
            });
        }
        Ok(Self { absolute, relative })
    }

    /// The error a sample may have against its baseline value: the absolute
    /// tolerance plus the relative one's share of the baseline's magnitude.
    #[must_use]
    pub fn allowed(&self, baseline: f64) -> f64 {
        self.absolute + self.relative * baseline.abs()
    }
}

/// One signal's errors against its baseline, counted row by row: how many
/// rows are outside the tolerance, the worst absolute error and where it is,
/// and the worst relative error.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ErrorTally {
    pub rows: usize,
    pub failed_rows: usize,
    pub maximum_absolute_error: f64,
    /// The X of the row the largest absolute error was first counted at;
    /// `None` until two values differ.
    pub maximum_error_at: Option<f64>,
    pub maximum_relative_error: f64,
    /// The largest magnitude either signal reads.
    pub largest_magnitude: f64,
}

/// How far a value read between two samples may stand from the exact one, as
/// a share of the larger sample: the line between them is five rounded
/// operations on their difference, at most twice that sample, and one on the
/// sum, each good to half of `f64::EPSILON`.
const READING_ROUNDING: f64 = 5.5 * f64::EPSILON;

impl ErrorTally {
    /// Count the row at `x`, and say whether it is outside the tolerance. The
    /// relative error is taken against the larger magnitude of the two, so it
    /// is symmetric; the tolerance is taken against the baseline.
    pub fn add(
        &mut self,
        x: f64,
        baseline: f64,
        candidate: f64,
        tolerance: NumericTolerance,
    ) -> bool {
        let absolute_error = (candidate - baseline).abs();
        let scale = baseline.abs().max(candidate.abs());
        let relative_error = if scale == 0.0 {
            0.0
        } else {
            absolute_error / scale
        };
        if absolute_error > self.maximum_absolute_error {
            self.maximum_absolute_error = absolute_error;
            self.maximum_error_at = Some(x);
        }
        self.maximum_relative_error = self.maximum_relative_error.max(relative_error);
        self.largest_magnitude = self.largest_magnitude.max(scale);
        // An error that is not a number is within no tolerance.
        let within = absolute_error <= tolerance.allowed(baseline);
        let failed = !within;
        self.rows += 1;
        self.failed_rows += usize::from(failed);
        failed
    }

    /// Whether no row failed and none differs by more than the rounding of
    /// the values read: the two signals are the same as far as their numbers
    /// can tell.
    fn is_rounding(&self) -> bool {
        self.failed_rows == 0
            && self.maximum_absolute_error <= READING_ROUNDING * self.largest_magnitude
    }

    /// The tally as a receipt records it. Errors that are the rounding of
    /// the values read are none.
    #[must_use]
    pub fn into_signal(self, signal_key: String) -> SignalComparison {
        let (absolute, at, relative) = if self.is_rounding() {
            (0.0, None, 0.0)
        } else {
            (
                self.maximum_absolute_error,
                self.maximum_error_at,
                self.maximum_relative_error,
            )
        };
        SignalComparison {
            signal_key,
            compared_rows: self.rows,
            failed_rows: self.failed_rows,
            maximum_absolute_error: absolute,
            maximum_error_at: at,
            maximum_relative_error: relative,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComparisonPolicy {
    pub tolerance: NumericTolerance,
    pub execution: ComparisonExecutionContract,
}

/// How a comparison's rows were made, stated in full. New algorithms must add
/// explicit variants rather than silently changing alignment or interpolation
/// semantics.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ComparisonExecutionContract {
    #[serde(default)]
    pub alignment: ComparisonAlignmentMethod,
    #[serde(default)]
    pub interpolation: ComparisonInterpolationPolicy,
    #[serde(default)]
    pub resampling: ComparisonResamplingPolicy,
    #[serde(default)]
    pub extrapolation: ComparisonExtrapolationPolicy,
    #[serde(default)]
    pub precision: ComparisonPrecisionPolicy,
}

impl ComparisonExecutionContract {
    pub fn validate(&self) -> Result<(), VisualizationError> {
        match &self.alignment {
            ComparisonAlignmentMethod::AbsoluteXAxis => {}
            ComparisonAlignmentMethod::FirstThresholdCrossing {
                signal_key,
                threshold,
                baseline_crossing,
                candidate_crossing,
            } => {
                validate_key("comparison.execution.alignment.signal-key", signal_key)?;
                if !threshold.is_finite()
                    || !baseline_crossing.is_finite()
                    || !candidate_crossing.is_finite()
                {
                    return Err(VisualizationError::InvalidValue {
                        field: "comparison.execution.alignment",
                        message: "threshold-crossing parameters must be finite".to_owned(),
                    });
                }
            }
            ComparisonAlignmentMethod::CrossCorrelation {
                signal_key,
                maximum_lag_samples,
                selected_lag_samples,
                sample_interval,
                coefficient,
                baseline_shift,
            } => {
                validate_key("comparison.execution.alignment.signal-key", signal_key)?;
                if *maximum_lag_samples == 0
                    || selected_lag_samples.unsigned_abs() > u64::from(*maximum_lag_samples)
                    || !sample_interval.is_finite()
                    || *sample_interval <= 0.0
                    || !coefficient.is_finite()
                    || !(-1.0..=1.0).contains(coefficient)
                    || !baseline_shift.is_finite()
                {
                    return Err(VisualizationError::InvalidValue {
                        field: "comparison.execution.alignment",
                        message:
                            "cross-correlation parameters are outside their exact numeric contract"
                                .to_owned(),
                    });
                }
            }
        }
        // Rows both runs hold are read as they are; any other rows are read
        // between samples. A moved baseline shares no axis with the result.
        let as_held = self.resampling == ComparisonResamplingPolicy::NoneRetainSourceGrid;
        if as_held != (self.interpolation == ComparisonInterpolationPolicy::NoneExactOnly)
            || (as_held && self.alignment != ComparisonAlignmentMethod::AbsoluteXAxis)
        {
            return Err(VisualizationError::InvalidValue {
                field: "comparison.execution",
                message:
                    "alignment, interpolation, and resampling policies form an inconsistent contract"
                        .to_owned(),
            });
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ComparisonAlignmentMethod {
    #[default]
    AbsoluteXAxis,
    FirstThresholdCrossing {
        #[serde(deserialize_with = "deserialize_key_string")]
        signal_key: String,
        threshold: f64,
        baseline_crossing: f64,
        candidate_crossing: f64,
    },
    CrossCorrelation {
        #[serde(deserialize_with = "deserialize_key_string")]
        signal_key: String,
        maximum_lag_samples: u32,
        selected_lag_samples: i64,
        sample_interval: f64,
        coefficient: f64,
        baseline_shift: f64,
    },
}

impl ComparisonAlignmentMethod {
    /// How far the baseline was moved along X before it was read.
    #[must_use]
    pub const fn baseline_shift(&self) -> f64 {
        match self {
            Self::AbsoluteXAxis => 0.0,
            Self::FirstThresholdCrossing {
                baseline_crossing,
                candidate_crossing,
                ..
            } => *candidate_crossing - *baseline_crossing,
            Self::CrossCorrelation { baseline_shift, .. } => *baseline_shift,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ComparisonInterpolationPolicy {
    #[default]
    NoneExactOnly,
    /// Straight between two samples of a run: in X, or in log X on a sweep
    /// spaced by a constant ratio.
    MonotoneLinear,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ComparisonResamplingPolicy {
    /// Both runs hold the same X values, and those are the rows.
    #[default]
    NoneRetainSourceGrid,
    /// A row at every X either run holds, over the stretch both cover.
    UnionOverlapGrid,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ComparisonExtrapolationPolicy {
    #[default]
    Forbid,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ComparisonPrecisionPolicy {
    #[default]
    SourceF64NoRounding,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ComparisonDisposition {
    Passed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SignalComparison {
    #[serde(deserialize_with = "deserialize_key_string")]
    pub signal_key: String,
    pub compared_rows: usize,
    pub failed_rows: usize,
    pub maximum_absolute_error: f64,
    /// The X, on the candidate's axis, of the first row that far from the
    /// baseline; `None` for a signal that does not differ.
    pub maximum_error_at: Option<f64>,
    pub maximum_relative_error: f64,
}

/// The stretch of X two runs were compared over, on the candidate's axis, and
/// how much of each run lies in it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ComparisonCoverage {
    pub first: f64,
    pub last: f64,
    /// The candidate's samples inside the stretch, of all it has.
    pub candidate_rows: usize,
    pub candidate_samples: usize,
    /// The baseline's samples inside the stretch, of all it has.
    pub baseline_rows: usize,
    pub baseline_samples: usize,
}

impl ComparisonCoverage {
    /// Whether every sample of both runs lies in the stretch.
    #[must_use]
    pub const fn is_whole(&self) -> bool {
        self.candidate_rows == self.candidate_samples && self.baseline_rows == self.baseline_samples
    }

    fn validate(&self, rows: usize) -> Result<(), VisualizationError> {
        let ordered = self.first.is_finite() && self.last.is_finite() && self.first <= self.last;
        if !ordered
            || self.candidate_rows > self.candidate_samples
            || self.baseline_rows > self.baseline_samples
            || rows < self.candidate_rows.max(self.baseline_rows)
            || rows > self.candidate_rows.saturating_add(self.baseline_rows)
        {
            return Err(VisualizationError::InvalidValue {
                field: "comparison-receipt.coverage",
                message:
                    "the compared rows must agree with the samples each run has in the stretch"
                        .to_owned(),
            });
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComparisonReceipt {
    pub baseline: DatasetBinding,
    pub candidate: DatasetBinding,
    pub policy: ComparisonPolicy,
    pub coverage: ComparisonCoverage,
    pub rows_compared: usize,
    pub signals: Vec<SignalComparison>,
    pub disposition: ComparisonDisposition,
}

impl ComparisonReceipt {
    pub fn validate_structure(&self) -> Result<(), VisualizationError> {
        self.policy.tolerance.validate()?;
        self.policy.execution.validate()?;
        if self.baseline.dataset_id == self.candidate.dataset_id {
            return Err(VisualizationError::InvalidValue {
                field: "comparison-receipt.datasets",
                message: "baseline and candidate must be distinct immutable datasets".to_owned(),
            });
        }
        if self.rows_compared == 0 || self.signals.is_empty() {
            return Err(VisualizationError::InvalidValue {
                field: "comparison-receipt",
                message: "a receipt must contain compared rows and at least one signal".to_owned(),
            });
        }
        self.coverage.validate(self.rows_compared)?;
        let mut signal_keys = HashSet::new();
        for signal in &self.signals {
            validate_key("comparison-receipt.signal-key", &signal.signal_key)?;
            if !signal_keys.insert(signal.signal_key.as_str()) {
                return Err(VisualizationError::DuplicateKey(signal.signal_key.clone()));
            }
            if signal.compared_rows != self.rows_compared
                || signal.failed_rows > signal.compared_rows
                || !signal.maximum_absolute_error.is_finite()
                || signal.maximum_absolute_error < 0.0
                || signal.maximum_error_at.is_some() != (signal.maximum_absolute_error > 0.0)
                || signal
                    .maximum_error_at
                    .is_some_and(|x| !(self.coverage.first <= x && x <= self.coverage.last))
                || !signal.maximum_relative_error.is_finite()
                || signal.maximum_relative_error < 0.0
            {
                return Err(VisualizationError::InvalidValue {
                    field: "comparison-receipt.signal",
                    message: "signal row counts and maximum errors must agree with the receipt"
                        .to_owned(),
                });
            }
        }
        let expected = if self.signals.iter().any(|signal| signal.failed_rows > 0) {
            ComparisonDisposition::Failed
        } else {
            ComparisonDisposition::Passed
        };
        if self.disposition != expected {
            return Err(VisualizationError::InvalidValue {
                field: "comparison-receipt.disposition",
                message: "disposition does not agree with signal outcomes".to_owned(),
            });
        }
        Ok(())
    }
}
