//! Signals of other runs an expression names with `@`.
//!
//! `V(out) - V(out)@baseline` is the difference between a result and the run
//! it is compared with. The other run's signal is read onto the evaluated
//! result's own X axis by the comparison's monotone interpolation, straight in
//! X or, on a sweep spaced by a constant ratio, straight in log X, and nothing
//! is extrapolated. `@baseline` moves the pinned run along X as the comparison
//! that pinned it did, so the difference drawn is the one it judged. Angles
//! are read the short way round. A signal is refused where the difference
//! would mean nothing: another X quantity, another unit, or no X the two runs
//! share.

use super::ast::CalculatorExpr;
use super::evaluator::EvaluationError;
use super::retained::{DatasetSource, find_waveform};
use crate::number_format::fmt_si_significant;
use crate::waveform::RetainedWaveform;
use crate::waveform_comparison::{AxisWarp, check_resampling_axis, resample_onto};
use crate::waveform_walk::{is_degrees, nearest_turn, unwrapped};
#[cfg(feature = "engine-evidence")]
use crate::{analysis_result::AnalysisResult, counterpart::counterpart, run::SimulationRun};

/// The name `@` reads the pinned baseline by.
pub const BASELINE: &str = "baseline";

/// The run a comparison pinned as the baseline, and how far that comparison
/// moved it along X.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PinnedBaseline {
    pub dataset: rspice_vocabulary::product::DatasetId,
    pub shift: f64,
}

/// A retained run an expression can read a signal of: its analysis that
/// matches the one evaluated.
pub struct NamedRun<'a, W> {
    /// The names `@` reads it by, matched without regard to case: `Run 3`,
    /// and [`BASELINE`] for the pinned one.
    pub names: Vec<String>,
    pub waveforms: &'a [W],
    pub coordinate_unit: Option<&'a str>,
    /// How far the run is moved along X when it is read as [`BASELINE`].
    pub baseline_shift: f64,
}

impl<W> NamedRun<'_, W> {
    /// How far the run is moved along X when it is read as `dataset`.
    fn shift(&self, dataset: &str) -> f64 {
        if dataset.eq_ignore_ascii_case(BASELINE) {
            self.baseline_shift
        } else {
            0.0
        }
    }
}

/// A retained run an expression can name but read nothing of, by the names
/// `@` knows it by: it holds no counterpart of the result evaluated.
#[derive(Debug, Clone)]
pub struct AbsentRun {
    pub names: Vec<String>,
    /// What it is missing, in a sentence.
    pub why: String,
}

/// The runs an expression evaluated over one result can name.
pub struct RunDatasets<'a, W> {
    /// The result evaluated: its signals and the unit of its X axis.
    pub own: &'a [W],
    pub coordinate_unit: Option<&'a str>,
    pub runs: Vec<NamedRun<'a, W>>,
    pub absent: Vec<AbsentRun>,
}

fn is_named(names: &[String], dataset: &str) -> bool {
    names.iter().any(|name| name.eq_ignore_ascii_case(dataset))
}

#[cfg(feature = "engine-evidence")]
impl<'a, W> RunDatasets<'a, W> {
    /// What an expression over `analysis` of `run` can read of `retained`,
    /// the runs kept with it: of each but `run` itself the counterpart of
    /// `analysis`, by the run's name, `Run 3`, and for `baseline`, the pinned
    /// one, also by [`BASELINE`].
    pub fn of<A, R>(
        run: &SimulationRun<A>,
        analysis: &'a AnalysisResult<W>,
        retained: impl IntoIterator<Item = &'a R>,
        baseline: Option<PinnedBaseline>,
    ) -> Self
    where
        A: AsRef<AnalysisResult<W>> + 'a,
        R: AsRef<SimulationRun<A>> + 'a,
    {
        let mut datasets = Self {
            own: &analysis.waveforms,
            coordinate_unit: analysis.waveform_coordinate_unit(),
            runs: Vec::new(),
            absent: Vec::new(),
        };
        for other in retained.into_iter().map(AsRef::as_ref) {
            if other.dataset_id == run.dataset_id {
                continue;
            }
            let name = format!("Run {}", other.id);
            let found = counterpart(run, analysis, other)
                .map_err(|absent| absent.sentence(analysis, &name));
            let mut names = vec![name];
            let pinned = baseline.filter(|baseline| baseline.dataset == other.dataset_id);
            if pinned.is_some() {
                names.push(BASELINE.to_owned());
            }
            match found.map(AsRef::as_ref) {
                Ok(found) => datasets.runs.push(NamedRun {
                    names,
                    waveforms: &found.waveforms,
                    coordinate_unit: found.waveform_coordinate_unit(),
                    baseline_shift: pinned.map_or(0.0, |baseline| baseline.shift),
                }),
                Err(why) => datasets.absent.push(AbsentRun { names, why }),
            }
        }
        datasets
    }
}

fn quantity(unit: Option<&str>) -> String {
    match unit {
        Some(unit) if !unit.is_empty() => unit.to_owned(),
        _ => "an unstated unit".to_owned(),
    }
}

/// Every sample of `values`: an expression is evaluated over every sample of its operands at
/// once, so a stored operand is read whole, and one larger than the loaded-results budget is
/// refused.
fn read(values: &crate::waveform::WaveformValues, what: &str) -> Result<Vec<f64>, EvaluationError> {
    values
        .read_whole()
        .map(std::borrow::Cow::into_owned)
        .map_err(|failure| EvaluationError::WaveformMismatch(format!("{what}: {failure}")))
}

/// Each run `expr` names with `@`, once, with the first signal it reads
/// there: `(signal, run)`.
#[must_use]
pub fn named_runs(expr: &CalculatorExpr) -> Vec<(String, String)> {
    let mut named: Vec<(String, String)> = Vec::new();
    for (signal, dataset) in expr.signals() {
        let Some(dataset) = dataset else { continue };
        if !named
            .iter()
            .any(|(_, run)| run.eq_ignore_ascii_case(dataset))
        {
            named.push((signal.to_owned(), dataset.to_owned()));
        }
    }
    named
}

/// Whether `expr` is a difference from another run: a subtraction one side
/// of which reads a signal of another run, as `V(out) - V(out)@baseline`.
#[must_use]
pub fn is_run_difference(expr: &CalculatorExpr) -> bool {
    matches!(
        expr,
        CalculatorExpr::BinaryOp { op: super::ast::BinaryOp::Sub, left, right }
            if !named_runs(left).is_empty() || !named_runs(right).is_empty()
    )
}

impl<W: AsRef<RetainedWaveform>> RunDatasets<'_, W> {
    fn run(&self, dataset: &str) -> Option<&NamedRun<'_, W>> {
        self.runs.iter().find(|run| is_named(&run.names, dataset))
    }

    /// How `signal@dataset` is read onto this result's axis, as a trace
    /// states it: the run by its first name, how far it is moved along X, and
    /// whether it is interpolated straight in X or in log X. `None` when it
    /// cannot be read.
    #[must_use]
    pub fn reading(&self, signal: &str, dataset: &str) -> Option<String> {
        let run = self.run(dataset)?;
        let source = find_waveform(run.waveforms, signal)?;
        let x = read(&source.x, signal).ok()?;
        let shift = run.shift(dataset);
        let moved = if shift == 0.0 {
            String::new()
        } else {
            let unit = run.coordinate_unit.unwrap_or("");
            format!(" moved by {}", fmt_si_significant(shift, unit, 4))
        };
        Some(format!(
            "{}{moved}, {}",
            run.names.first()?,
            AxisWarp::of(&x).words()
        ))
    }
}

impl<W: AsRef<RetainedWaveform>> RunDatasets<'_, W> {
    /// Bring each of `angles`, another run's `signal` in degrees at each X of
    /// `axis`, to the turn nearest what this result reads there, so that the
    /// difference of the two is the short way round. Where this result holds
    /// no such signal they stand between -180 and 180 degrees.
    fn turn_beside_own(
        &self,
        signal: &str,
        axis: &[f64],
        angles: &mut [f64],
    ) -> Result<(), EvaluationError> {
        let own = match find_waveform(self.own, signal) {
            Some(own) => {
                let (x, y) = (read(&own.x, signal)?, read(&own.y, signal)?);
                resample_onto(&x, &y, axis, AxisWarp::of(&x))
            }
            None => vec![0.0; angles.len()],
        };
        for (angle, own) in angles.iter_mut().zip(own) {
            if own.is_finite() {
                *angle = nearest_turn(*angle, own);
            }
        }
        Ok(())
    }
}

impl<W: AsRef<RetainedWaveform>> DatasetSource for RunDatasets<'_, W> {
    fn waveform_on(
        &self,
        signal: &str,
        dataset: &str,
        axis: &[f64],
    ) -> Result<RetainedWaveform, EvaluationError> {
        let run = self.run(dataset).ok_or_else(|| {
            let absent = self
                .absent
                .iter()
                .find(|absent| is_named(&absent.names, dataset));
            EvaluationError::IdentifierNotFound(if let Some(absent) = absent {
                format!("{signal}@{dataset}: {}", absent.why)
            } else if dataset.eq_ignore_ascii_case(BASELINE) {
                format!(
                    "{signal}@{dataset}: no baseline is pinned here; compare this result with \
                         another run first, or name a run, as in {signal}@\"Run 2\""
                )
            } else {
                format!("{signal}@{dataset}: no run is named {dataset}")
            })
        })?;
        let named = format!("{signal}@{dataset}");
        if run.coordinate_unit != self.coordinate_unit {
            return Err(EvaluationError::WaveformMismatch(format!(
                "{named} sweeps X in {} and this result sweeps it in {}, so the two cannot be \
                 read on one axis",
                quantity(run.coordinate_unit),
                quantity(self.coordinate_unit),
            )));
        }
        let source = find_waveform(run.waveforms, signal).ok_or_else(|| {
            EvaluationError::IdentifierNotFound(format!("{named}: {dataset} holds no {signal}"))
        })?;
        if let Some(own) = find_waveform(self.own, signal)
            && own.unit != source.unit
        {
            return Err(EvaluationError::WaveformMismatch(format!(
                "{signal} is in {} here and in {} in {dataset}",
                quantity(own.unit.as_deref()),
                quantity(source.unit.as_deref()),
            )));
        }
        let x = read(&source.x, &named)?;
        check_resampling_axis(&named, &x).map_err(EvaluationError::WaveformMismatch)?;
        let shift = run.shift(dataset);
        let (first, last) = (x[0] + shift, x[x.len() - 1] + shift);
        if !axis.iter().any(|value| (first..=last).contains(value)) {
            let here = axis.iter().copied().filter(|value| value.is_finite()).fold(
                None,
                |range: Option<(f64, f64)>, value| {
                    Some(range.map_or((value, value), |(low, high)| {
                        (low.min(value), high.max(value))
                    }))
                },
            );
            let unit = self.coordinate_unit.unwrap_or("");
            let span = |(low, high): (f64, f64)| {
                format!(
                    "{} to {}",
                    fmt_si_significant(low, unit, 4),
                    fmt_si_significant(high, unit, 4)
                )
            };
            return Err(EvaluationError::WaveformMismatch(format!(
                "{named} covers {}, which no X of this result ({}) falls in",
                span((first, last)),
                here.map_or_else(|| "no samples".to_owned(), span),
            )));
        }
        let warp = AxisWarp::of(&x);
        // Each X where the run itself stands. One inside its stretch stays
        // inside: a moved X can round past the end it lies on.
        let (start, end) = (x[0], x[x.len() - 1]);
        let places: Vec<f64> = axis
            .iter()
            .map(|&value| {
                if (first..=last).contains(&value) {
                    (value - shift).clamp(start, end)
                } else {
                    f64::NAN
                }
            })
            .collect();
        let resample = |values: &crate::waveform::WaveformValues| {
            read(values, &named).map(|values| resample_onto(&x, &values, &places, warp))
        };
        let y = if is_degrees(source.unit.as_deref()) {
            let turned = unwrapped(&read(&source.y, &named)?);
            let mut angles = resample_onto(&x, &turned, &places, warp);
            self.turn_beside_own(signal, axis, &mut angles)?;
            angles
        } else {
            resample(&source.y)?
        };
        let mut waveform = RetainedWaveform::new(named.as_str(), axis.to_vec(), y);
        waveform.unit.clone_from(&source.unit);
        if let Some(complex) = &source.complex {
            waveform = waveform.with_complex_components(
                named.as_str(),
                resample(&complex.real)?,
                resample(&complex.imag)?,
            );
        }
        Ok(waveform)
    }
}

#[cfg(test)]
mod tests;
