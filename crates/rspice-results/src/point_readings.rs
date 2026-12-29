//! What a run read under one name, point by point: a measurement of the
//! netlist or an output of a test, over the corners, sweep points and trials
//! the run solved. Which of them failed and which never ran are readings too,
//! so a page that shows the least and the greatest can say how many points
//! they are of.

use crate::analysis_result::AnalysisResult;
use crate::provenance::{
    AnalysisResultFamilyMember, AnalysisResultProvenance, AnalysisResultPvtPoint,
};
use crate::run::SimulationRun;
use crate::waveform::RetainedWaveform;

/// What one point read.
#[derive(Debug, Clone, PartialEq)]
pub enum PointValue {
    /// A number, in its unit where the measurement has one.
    Value(f64, Option<String>),
    /// Nothing, because the simulation or the measurement failed: why.
    Failed(String),
    /// Nothing, because the run has not solved the point.
    NotRun,
}

/// One point's reading.
#[derive(Debug, Clone, PartialEq)]
pub struct PointReading {
    /// What tells the point from the others: a corner's name, a point's
    /// conditions, `Trial 7`, `Point 2k`. `None` for the one reading of an
    /// analysis solved at no point of its own.
    pub point: Option<String>,
    /// Whether it is the nominal point, solved under the test's own
    /// conditions.
    pub nominal: bool,
    pub value: PointValue,
}

/// Where among its run's points an analysis was solved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PointPlace {
    /// What tells the point from the others: a corner's name, a point's
    /// conditions, `Trial 7`, `Point 2k`. `None` for an analysis solved at no
    /// point of its own.
    pub name: Option<String>,
    pub kind: PointKind,
}

/// What made a point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointKind {
    /// The test's own conditions.
    Nominal,
    /// A named corner.
    Corner,
    /// A temperature, a supply, or a value that was swept.
    Sweep,
    /// A Monte Carlo draw.
    Trial,
}

impl PointPlace {
    /// The point of the analysis `provenance` is of.
    #[must_use]
    pub fn of(provenance: Option<&AnalysisResultProvenance>) -> Self {
        let point = provenance.and_then(AnalysisResultProvenance::pvt_point);
        let member = provenance.and_then(|provenance| provenance.family_member());
        let words = [point.map(point_words), member.map(|member| member.label())];
        let words = words.into_iter().flatten().collect::<Vec<_>>();
        let drawn = matches!(
            member,
            Some(AnalysisResultFamilyMember::MonteCarloTrial { .. })
        ) || point.is_some_and(|point| point.trial().is_some());
        Self {
            name: (!words.is_empty()).then(|| words.join(", ")),
            kind: if drawn {
                PointKind::Trial
            } else if member.is_some() {
                PointKind::Sweep
            } else {
                match point {
                    None => PointKind::Nominal,
                    Some(point) if point.is_nominal() => PointKind::Nominal,
                    Some(point) if point.corner().is_some() => PointKind::Corner,
                    Some(_) => PointKind::Sweep,
                }
            },
        }
    }
}

impl PointReading {
    fn at(provenance: Option<&AnalysisResultProvenance>, value: PointValue) -> Self {
        let place = PointPlace::of(provenance);
        Self {
            nominal: place.kind == PointKind::Nominal,
            point: place.name,
            value,
        }
    }

    /// The number the point read, when it read one.
    #[must_use]
    pub const fn number(&self) -> Option<f64> {
        match &self.value {
            PointValue::Value(value, _) => Some(*value),
            PointValue::Failed(_) | PointValue::NotRun => None,
        }
    }
}

/// A point by its corner's name, which for a trial ends in the trial's; one
/// with no name by its trial, or by its conditions.
fn point_words(point: &AnalysisResultPvtPoint) -> String {
    match (point.corner(), point.trial()) {
        (Some(corner), _) => corner.to_owned(),
        (None, Some(trial)) => format!("Trial {}", trial.number),
        (None, None) => point.words(),
    }
}

/// What every point of `run` read, in run order. `read` gives what an analysis
/// read, by its place in the run, or why it read nothing; `None` where it
/// has no such reading.
///
/// The points are those of the first analysis of the test, or of the deck,
/// that has the reading: another analysis that reads the same name reads
/// something else. A point of it that failed to simulate, or that the run has
/// not solved, is a reading without a number.
pub fn by_point<W: AsRef<RetainedWaveform>, A: AsRef<AnalysisResult<W>>>(
    run: &SimulationRun<A>,
    read: impl Fn(usize, &AnalysisResult<W>) -> Option<Result<(f64, Option<String>), String>>,
) -> Vec<PointReading> {
    let source = |analysis: &AnalysisResult<W>| {
        analysis.provenance().map(|provenance| {
            (
                provenance.authored_source_instance_id(),
                analysis.analysis_type,
            )
        })
    };
    let mut of = None;
    let mut before = Vec::new();
    let mut readings = Vec::new();
    for (position, analysis) in run.analyses.iter().enumerate() {
        let analysis = analysis.as_ref();
        // The run lists what it has not finished itself.
        if analysis.is_unfinished() || of.is_some_and(|of| of != source(analysis)) {
            continue;
        }
        let value = match read(position, analysis) {
            Some(Ok((value, unit))) => PointValue::Value(value, unit),
            Some(Err(why)) => PointValue::Failed(why),
            None if !analysis.success => {
                let why = analysis
                    .error_message
                    .clone()
                    .unwrap_or_else(|| "The simulation failed at this point.".to_owned());
                let failed = PointReading::at(analysis.provenance(), PointValue::Failed(why));
                match of {
                    Some(_) => readings.push(failed),
                    // Whose point it is is known once one of them has the
                    // reading.
                    None => before.push((source(analysis), failed)),
                }
                continue;
            }
            None => continue,
        };
        if of.is_none() {
            let own = source(analysis);
            of = Some(own);
            readings.extend(
                before
                    .drain(..)
                    .filter(|(source, _)| *source == own && own.is_some())
                    .map(|(_, failed)| failed),
            );
        }
        readings.push(PointReading::at(analysis.provenance(), value));
        // An analysis of no recorded source is alone.
        if of == Some(None) {
            break;
        }
    }
    if let Some(Some((authored, kind))) = of {
        readings.extend(
            run.unrun_solves()
                .into_iter()
                .filter(|solve| solve.analysis == authored && solve.analysis_type == kind)
                .map(|solve| PointReading {
                    point: solve.pvt_point.map(point_words),
                    nominal: solve
                        .pvt_point
                        .is_none_or(AnalysisResultPvtPoint::is_nominal),
                    value: PointValue::NotRun,
                }),
        );
    }
    readings
}

/// What every point of `run` measured under `name`, a `.MEAS` statement's or
/// an analysis's own.
pub fn measured_by_point<W: AsRef<RetainedWaveform>, A: AsRef<AnalysisResult<W>>>(
    run: &SimulationRun<A>,
    name: &str,
) -> Vec<PointReading> {
    by_point(run, |_, analysis| {
        let measured = analysis
            .measurements
            .iter()
            .find(|measured| measured.name == name)?;
        Some(match (&measured.error, measured.value) {
            (Some(error), _) => Err(error.clone()),
            (None, Some(value)) => Ok((
                value,
                measured
                    .units
                    .as_ref()
                    .and_then(|units| units.value.symbol())
                    .map(str::to_owned),
            )),
            (None, None) => Err("The netlist measured no value.".to_owned()),
        })
    })
}

/// A run's readings of one name in a line: where it was least and greatest,
/// and at how many points it read nothing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spread<'a> {
    pub least: &'a PointReading,
    pub greatest: &'a PointReading,
    /// The nominal point's reading, when it read a number.
    pub nominal: Option<&'a PointReading>,
    pub failed: usize,
    pub not_run: usize,
}

/// The spread of `readings`; `None` when no point read a number.
#[must_use]
pub fn spread(readings: &[PointReading]) -> Option<Spread<'_>> {
    let mut numbers = readings
        .iter()
        .filter_map(|reading| Some((reading, reading.number()?)));
    let first = numbers.next()?;
    let (least, greatest) = numbers.fold((first, first), |(least, greatest), at| {
        (
            if at.1 < least.1 { at } else { least },
            if at.1 > greatest.1 { at } else { greatest },
        )
    });
    let count =
        |of: fn(&PointValue) -> bool| readings.iter().filter(|reading| of(&reading.value)).count();
    Some(Spread {
        least: least.0,
        greatest: greatest.0,
        nominal: readings
            .iter()
            .find(|reading| reading.nominal && reading.number().is_some()),
        failed: count(|value| matches!(value, PointValue::Failed(_))),
        not_run: count(|value| matches!(value, PointValue::NotRun)),
    })
}
