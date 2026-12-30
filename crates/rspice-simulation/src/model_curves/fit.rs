//! Fitting a model's parameters to the points read off its datasheet.
//!
//! What is made smaller is the error the legend shows: how far each point
//! lies from its curve, relative to the point, as a root mean square over
//! every point of every bench and temperature that has points. It is made
//! smaller by damped least squares (Levenberg-Marquardt) over the benches'
//! own solves, each derivative taken by solving them again with one
//! parameter moved a little. A parameter that is positive by nature moves
//! in its logarithm, and each is held to its physical range.

use std::f64::consts::LN_2;

use rspice_core::abort_signal::AbortSignal;
use rspice_model_library::DatasheetCurve;
use serde::{Deserialize, Serialize};

use super::datasheet::{DatasheetBiases, DatasheetPoints, curve_at, relative_error};
use super::solve::each;
use super::{Biases, CurveData, CurveModel, CurveRequest, CurveRunError, CurveSet, Fixture};

#[cfg(test)]
mod tests;

/// How far a parameter is moved to take a derivative: a thousandth of
/// itself, or of its scale.
const NUDGE: f64 = 1.0e-3;
/// How far points read off a datasheet's plot lie from where its curve
/// passes, relative to each. The points decide a parameter where a spread
/// this size moves it by less than a factor of two, or by less than its
/// scale.
const READING_SPREAD: f64 = 0.01;
/// The fall in the squared error, relative to it, below which an iteration
/// counts as no fall. Two such in a row and the error has stopped falling.
const STILL: f64 = 1.0e-6;
/// The error, in percent, above which a descent that has stopped is taken
/// to have stalled short of the model, so that other starts are tried.
const STALLED_ABOVE: f64 = 5.0;
/// The damping past which no step lowers the error.
const MOST_DAMPING: f64 = 1.0e12;
/// How far the points move, relative to each and as a root mean square,
/// for each unit a parameter moves, below which it moves them not at all.
const INERT: f64 = 1.0e-6;

/// One parameter the fit may change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FitParameter {
    pub name: String,
    /// What stands for its value in the model's text.
    pub marker: String,
    /// Its value now.
    pub value: f64,
    /// The physical range it is held to. A range above zero is moved
    /// through in its logarithm.
    pub low: f64,
    pub high: f64,
}

/// What is asked of the parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FitTask {
    /// Only which of them the points decide.
    Measure,
    /// Fit them.
    Fit,
}

/// A fit asked for: the model with each parameter's value written as its
/// marker, the parameters, and the curves read off the datasheet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FitRequest {
    pub task: FitTask,
    pub model: CurveModel,
    pub parameters: Vec<FitParameter>,
    pub points: Vec<DatasheetCurve>,
}

/// The fit as it stands while it runs: each parameter's value, and the
/// error there in percent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FitStep {
    pub values: Vec<f64>,
    pub error: f64,
}

/// What a fit request answers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FitOutcome {
    /// Whether the points decide each parameter.
    Measured(Vec<bool>),
    Fitted(FitAnswer),
}

/// What a fit came to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FitAnswer {
    /// Each parameter's value: as fitted, to four significant figures; as
    /// given where the fit left it alone, or where it did not improve the
    /// model.
    pub values: Vec<f64>,
    /// The error the legend shows, in percent, at the values given and at
    /// those answered; none where no curve reaches a point.
    pub before: Option<f64>,
    pub after: Option<f64>,
    /// Whether the values answered are better than those given.
    pub improved: bool,
    /// The parameters fitted that end on a limit of their range.
    pub on_limit: Vec<usize>,
    /// The parameters the points cannot decide, left as they were.
    pub undecided: Vec<usize>,
}

/// Encode a fit request for the browser worker.
pub fn encode_fit_request(request: &FitRequest) -> Result<String, String> {
    serde_json::to_string(request)
        .map_err(|error| format!("Could not encode the fit request: {error}"))
}

/// Decode a fit request the browser worker was sent.
pub fn decode_fit_request(text: &str) -> Result<FitRequest, String> {
    serde_json::from_str(text).map_err(|error| format!("The fit request is unreadable: {error}"))
}

/// Encode how a fit stands, for the trip back from the browser worker.
pub fn encode_fit_step(step: &FitStep) -> Result<String, String> {
    serde_json::to_string(step).map_err(|error| format!("Could not encode the fit's step: {error}"))
}

/// Decode how a fit stands, as the browser worker sent it.
pub fn decode_fit_step(text: &str) -> Result<FitStep, String> {
    serde_json::from_str(text).map_err(|error| format!("The fit's step is unreadable: {error}"))
}

/// Encode a fit's answer for the trip back from the browser worker.
pub fn encode_fit_answer(answer: &Result<FitOutcome, CurveRunError>) -> Result<Vec<u8>, String> {
    serde_json::to_vec(answer).map_err(|error| format!("Could not encode the fit: {error}"))
}

/// Decode a fit's answer the browser worker sent back.
pub fn decode_fit_answer(bytes: &[u8]) -> Result<Result<FitOutcome, CurveRunError>, String> {
    serde_json::from_slice(bytes).map_err(|error| format!("The fit is unreadable: {error}"))
}

/// `text` with each parameter's marker replaced by its value in `values`.
#[must_use]
pub fn text_at(text: &str, parameters: &[FitParameter], values: &[f64]) -> String {
    let mut text = text.to_owned();
    for (parameter, value) in parameters.iter().zip(values) {
        if text.contains(&parameter.marker) {
            text = text.replace(&parameter.marker, &format!("{value:e}"));
        }
    }
    text
}

/// `model` with each parameter's marker replaced by its value in `values`.
#[must_use]
pub fn model_at(model: &CurveModel, parameters: &[FitParameter], values: &[f64]) -> CurveModel {
    let mut model = model.clone();
    for library in &mut model.libraries {
        for file in &mut library.sources {
            let text = file.source.text();
            if parameters
                .iter()
                .any(|parameter| text.contains(&parameter.marker))
            {
                file.source = text_at(text, parameters, values).into_bytes().into();
            }
        }
    }
    model.instance_parameters = text_at(&model.instance_parameters, parameters, values);
    model
}

/// `value` to the four significant figures a fit writes it with.
#[must_use]
pub fn four_figures(value: f64) -> f64 {
    if value == 0.0 || !value.is_finite() {
        return value;
    }
    format!("{value:.3e}").parse().unwrap_or(value)
}

/// Fit `request`'s parameters to its points, or with
/// [`FitTask::Measure`] say only which of them the points decide.
/// `progress` is told each time the error falls. A raised `abort` stops
/// the solves under way and answers [`CurveRunError::Cancelled`].
pub fn fit(
    request: &FitRequest,
    abort: &dyn AbortSignal,
    progress: &mut dyn FnMut(&FitStep),
) -> Result<FitOutcome, CurveRunError> {
    let (problem, sets) = Problem::new(request, abort)?;
    let given = request
        .parameters
        .iter()
        .map(|parameter| parameter.value)
        .collect::<Vec<_>>();
    let before = problem.legend_error(&sets);
    let all = (0..given.len()).collect::<Vec<_>>();
    let start = (0..given.len())
        .map(|at| problem.space.to_u(at, given[at]))
        .collect::<Vec<_>>();
    let failed = |failure: Failure| match failure {
        Failure::Cancelled => CurveRunError::Cancelled,
        Failure::Unsolved(why) => {
            CurveRunError::Request(format!("The model could not be measured. {why}"))
        }
    };
    let residuals = problem.residuals_at(&start).map_err(failed)?;
    let columns = problem.jacobian(&start, &residuals, &all).map_err(failed)?;
    let at_start = decided(&columns);
    if request.task == FitTask::Measure {
        return Ok(FitOutcome::Measured(at_start));
    }
    // A start far off can leave a parameter with little to do there that
    // the points decide nearer the model, so only one that moves them not at
    // all is left alone now; the rest are judged where the fit ends.
    let moves = |at: &usize| {
        let column = &columns[*at];
        (dot(column, column) / column.len() as f64).sqrt() > INERT
    };
    let mut free = all.iter().copied().filter(moves).collect::<Vec<_>>();
    let mut undecided = all
        .iter()
        .copied()
        .filter(|at| !moves(at))
        .collect::<Vec<_>>();
    let mut reported = Reported {
        cost: f64::INFINITY,
        progress,
    };
    let mut u = start.clone();
    while !free.is_empty() {
        let mut found = problem
            .descend(u.clone(), &free, &mut reported)
            .map_err(failed)?;
        if problem.percent(found.cost) > STALLED_ABOVE {
            for other in problem.space.other_starts(&start, &free) {
                let tried = problem
                    .descend(other, &free, &mut reported)
                    .map_err(failed)?;
                if tried.cost < found.cost {
                    found = tried;
                }
            }
        }
        u = found.u;
        // Where it ended the points must still decide each parameter; one
        // they no longer do is put back and the rest fitted again.
        let residuals = problem.residuals_at(&u).map_err(failed)?;
        let columns = problem.jacobian(&u, &residuals, &free).map_err(failed)?;
        let lost = free
            .iter()
            .zip(decided(&columns))
            .filter_map(|(at, decided)| (!decided).then_some(*at))
            .collect::<Vec<_>>();
        if lost.is_empty() {
            break;
        }
        for at in &lost {
            u[*at] = start[*at];
        }
        free.retain(|at| !lost.contains(at));
        undecided.extend(lost);
    }
    undecided.sort_unstable();

    let mut values = given.clone();
    for at in &free {
        values[*at] = four_figures(problem.space.to_p(*at, u[*at]));
    }
    let after = if free.is_empty() {
        before
    } else {
        let sets = problem.solve(&values).map_err(failed)?;
        problem.legend_error(&sets)
    };
    let improved = !free.is_empty()
        && match (before, after) {
            (Some(before), Some(after)) => after < before,
            (None, Some(_)) => true,
            (_, None) => false,
        };
    let on_limit = if improved {
        free.iter()
            .copied()
            .filter(|at| problem.space.on_limit(*at, u[*at]))
            .collect()
    } else {
        values = given;
        Vec::new()
    };
    Ok(FitOutcome::Fitted(FitAnswer {
        values,
        before,
        after: if improved { after } else { before },
        improved,
        on_limit,
        undecided,
    }))
}

/// Why a solve gave no error to make smaller.
enum Failure {
    Cancelled,
    Unsolved(String),
}

impl From<CurveRunError> for Failure {
    fn from(error: CurveRunError) -> Self {
        match error {
            CurveRunError::Cancelled => Self::Cancelled,
            CurveRunError::Request(why) => Self::Unsolved(why),
        }
    }
}

/// A bench the points were taken on, at the biases they were taken at.
struct Bench {
    fixture: Fixture,
    biases: Biases,
    points: Vec<DatasheetPoints>,
}

/// A point the error counts: its bench, its curve of points there and its
/// place on that.
struct Place {
    bench: usize,
    curve: usize,
    point: usize,
}

/// The best error the fit has told of, and whom it tells.
struct Reported<'a> {
    cost: f64,
    progress: &'a mut dyn FnMut(&FitStep),
}

/// Where a descent stopped, and its squared error there.
struct Descent {
    u: Vec<f64>,
    cost: f64,
}

/// The fit's problem: the benches, the points the error counts, and the
/// space the parameters move in.
struct Problem<'a> {
    request: &'a FitRequest,
    benches: Vec<Bench>,
    places: Vec<Place>,
    space: Space,
    abort: &'a dyn AbortSignal,
}

impl<'a> Problem<'a> {
    /// The benches of `request`'s points, each at the biases its points
    /// were taken at, and the points a curve of the model as given passes
    /// near; with what the model as given draws.
    fn new(
        request: &'a FitRequest,
        abort: &'a dyn AbortSignal,
    ) -> Result<(Self, Vec<CurveSet>), CurveRunError> {
        let space = Space::of(&request.parameters)?;
        let device = request.model.device;
        let points = request
            .points
            .iter()
            .filter_map(|curve| DatasheetPoints::of(device, curve))
            .collect::<Vec<_>>();
        let given = request
            .parameters
            .iter()
            .map(|parameter| parameter.value)
            .collect::<Vec<_>>();
        let model = model_at(&request.model, &request.parameters, &given);
        let mut benches = Vec::new();
        for &fixture in device.fixtures() {
            let Some(datasheet) = DatasheetBiases::of(fixture, &points) else {
                continue;
            };
            let defaults = super::default_biases(&model, fixture, abort)?;
            benches.push(Bench {
                fixture,
                biases: datasheet.over(defaults),
                points: points
                    .iter()
                    .filter(|points| points.fixture == fixture)
                    .cloned()
                    .collect(),
            });
        }
        if benches.is_empty() {
            return Err(CurveRunError::Request(
                "No bench of the model draws the points given.".to_owned(),
            ));
        }
        let mut problem = Self {
            request,
            benches,
            places: Vec::new(),
            space,
            abort,
        };
        let sets = problem.solve(&given).map_err(|failure| match failure {
            Failure::Cancelled => CurveRunError::Cancelled,
            Failure::Unsolved(why) => CurveRunError::Request(format!(
                "The model as it stands could not be measured. {why}"
            )),
        })?;
        for (bench, (held, set)) in problem.benches.iter().zip(&sets).enumerate() {
            for (curve, points) in held.points.iter().enumerate() {
                let Some((Ok(data), log_x)) = curve_of(set, points) else {
                    continue;
                };
                for (point, (&x, &y)) in points.x.iter().zip(&points.y).enumerate() {
                    if relative_error(1.0, y).is_some() && reach(data, x, log_x).is_some() {
                        problem.places.push(Place {
                            bench,
                            curve,
                            point,
                        });
                    }
                }
            }
        }
        if problem.places.is_empty() {
            return Err(CurveRunError::Request(
                "None of the points lies where a curve of the model is drawn.".to_owned(),
            ));
        }
        Ok((problem, sets))
    }

    /// Each bench solved with the parameters at `values`.
    fn solve(&self, values: &[f64]) -> Result<Vec<CurveSet>, Failure> {
        let model = model_at(&self.request.model, &self.request.parameters, values);
        each(&self.benches, |bench| {
            super::run(
                &CurveRequest {
                    model: model.clone(),
                    fixture: bench.fixture,
                    biases: Some(bench.biases.clone()),
                    datasheet: None,
                },
                self.abort,
            )
        })
        .into_iter()
        .map(|set| set.map_err(Failure::from))
        .collect()
    }

    /// How far each point counted lies from its curve, relative to it, with
    /// the parameters at `u`. A curve that falls short of a point is carried
    /// on along its end, so that the error still says how far it is.
    fn residuals_at(&self, u: &[f64]) -> Result<Vec<f64>, Failure> {
        let values = self.space.values(u);
        let sets = self.solve(&values)?;
        self.places
            .iter()
            .map(|place| {
                let points = &self.benches[place.bench].points[place.curve];
                let Some((data, log_x)) = curve_of(&sets[place.bench], points) else {
                    return Err(Failure::Unsolved(
                        "A curve the points lie on was not drawn.".to_owned(),
                    ));
                };
                let data = data.map_err(|why| Failure::Unsolved(why.to_owned()))?;
                let model = reach(data, points.x[place.point], log_x).ok_or_else(|| {
                    Failure::Unsolved("A curve the points lie on has no values.".to_owned())
                })?;
                Ok(relative_error(model, points.y[place.point]).unwrap_or(0.0))
            })
            .collect()
    }

    /// The error the legend shows over `sets`: each point between its
    /// curve's ends, in percent.
    fn legend_error(&self, sets: &[CurveSet]) -> Option<f64> {
        let mut squares = 0.0;
        let mut counted = 0_usize;
        for (bench, set) in self.benches.iter().zip(sets) {
            for points in &bench.points {
                let Some((Ok(data), log_x)) = curve_of(set, points) else {
                    continue;
                };
                for (model, &point) in curve_at(data, &points.x, log_x).into_iter().zip(&points.y) {
                    if let Some(relative) = model.and_then(|model| relative_error(model, point)) {
                        squares += relative * relative;
                        counted += 1;
                    }
                }
            }
        }
        (counted > 0).then(|| (squares / counted as f64).sqrt() * 100.0)
    }

    /// A squared error as the root mean square the legend gives, in percent.
    fn percent(&self, cost: f64) -> f64 {
        (cost / self.places.len() as f64).sqrt() * 100.0
    }

    /// How each point counted moves with each of `free`, at `u` where the
    /// points lie `residuals` off: one column of the Jacobian for each,
    /// each solved at once. A parameter the benches cannot be solved for
    /// when moved has a column of nothing.
    fn jacobian(
        &self,
        u: &[f64],
        residuals: &[f64],
        free: &[usize],
    ) -> Result<Vec<Vec<f64>>, Failure> {
        each(free, |&at| {
            let nudge = if self.space.log[at] {
                NUDGE
            } else {
                NUDGE * u[at].abs().max(1.0)
            };
            let (_, high) = self.space.bounds(at);
            let step = if u[at] + nudge <= high { nudge } else { -nudge };
            let mut moved = u.to_vec();
            moved[at] += step;
            match self.residuals_at(&moved) {
                Ok(now) => Ok(now
                    .iter()
                    .zip(residuals)
                    .map(|(now, then)| (now - then) / step)
                    .collect()),
                Err(Failure::Unsolved(_)) => Ok(vec![0.0; residuals.len()]),
                Err(Failure::Cancelled) => Err(Failure::Cancelled),
            }
        })
        .into_iter()
        .collect()
    }

    /// Damped least squares from `u`, moving `free`, until the error stops
    /// falling or no step lowers it. A start the benches cannot be solved
    /// at goes nowhere.
    fn descend(
        &self,
        mut u: Vec<f64>,
        free: &[usize],
        reported: &mut Reported<'_>,
    ) -> Result<Descent, Failure> {
        let mut residuals = match self.residuals_at(&u) {
            Ok(residuals) => residuals,
            Err(Failure::Unsolved(_)) => {
                return Ok(Descent {
                    u,
                    cost: f64::INFINITY,
                });
            }
            Err(Failure::Cancelled) => return Err(Failure::Cancelled),
        };
        let mut cost = dot(&residuals, &residuals);
        let mut damping = 1.0e-3;
        let mut still = 0;
        loop {
            if self.abort.is_aborted() {
                return Err(Failure::Cancelled);
            }
            // A parameter on a limit that the error would push past it is
            // held there for the step.
            let columns = self.jacobian(&u, &residuals, free)?;
            let gradient = columns
                .iter()
                .map(|column| dot(column, &residuals))
                .collect::<Vec<_>>();
            let moving = (0..free.len())
                .filter(|&k| {
                    let (low, high) = self.space.bounds(free[k]);
                    let at = u[free[k]];
                    !(at <= low && gradient[k] > 0.0 || at >= high && gradient[k] < 0.0)
                })
                .collect::<Vec<_>>();
            let normal = moving
                .iter()
                .map(|&row| {
                    moving
                        .iter()
                        .map(|&column| dot(&columns[row], &columns[column]))
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>();
            let downhill = moving.iter().map(|&k| -gradient[k]).collect::<Vec<_>>();
            let mut stepped = None;
            while damping <= MOST_DAMPING {
                if self.abort.is_aborted() {
                    return Err(Failure::Cancelled);
                }
                let Some(step) = damped_step(&normal, &downhill, damping) else {
                    damping *= 4.0;
                    continue;
                };
                let mut trial = u.clone();
                for (k, change) in moving.iter().zip(step) {
                    let at = free[*k];
                    let (low, high) = self.space.bounds(at);
                    trial[at] = (u[at] + change).clamp(low, high);
                }
                if trial == u {
                    break;
                }
                match self.residuals_at(&trial) {
                    Ok(now) if dot(&now, &now) < cost => {
                        stepped = Some((trial, now));
                        damping = (damping / 3.0).max(1.0e-12);
                        break;
                    }
                    Ok(_) | Err(Failure::Unsolved(_)) => damping *= 4.0,
                    Err(Failure::Cancelled) => return Err(Failure::Cancelled),
                }
            }
            let Some((trial, now)) = stepped else {
                return Ok(Descent { u, cost });
            };
            let fallen = dot(&now, &now);
            let fall = (cost - fallen) / cost;
            u = trial;
            residuals = now;
            cost = fallen;
            if cost < reported.cost {
                reported.cost = cost;
                (reported.progress)(&FitStep {
                    values: self.space.values(&u),
                    error: self.percent(cost),
                });
            }
            if self.percent(cost) < 1.0e-9 {
                return Ok(Descent { u, cost });
            }
            still = if fall < STILL { still + 1 } else { 0 };
            if still >= 2 {
                return Ok(Descent { u, cost });
            }
        }
    }
}

/// The curve of `set` that `points` were read off, and whether its X axis
/// is in decades.
fn curve_of<'s>(
    set: &'s CurveSet,
    points: &DatasheetPoints,
) -> Option<(Result<&'s CurveData, &'s str>, bool)> {
    let pane = set.panes.get(points.pane)?;
    let curve = pane.curves.iter().find(|curve| points.are_of(set, curve))?;
    Some((curve.outcome.as_ref().map_err(String::as_str), pane.x.log))
}

/// What `curve` passes through at `x`: between its ends as the legend
/// reads it, beyond them along its end segment. `None` where `x` has no
/// place on the axis or the curve no values.
fn reach(curve: &CurveData, x: f64, log_x: bool) -> Option<f64> {
    if let Some(Some(value)) = curve_at(curve, &[x], log_x).first() {
        return Some(*value);
    }
    if !x.is_finite() || log_x && x <= 0.0 {
        return None;
    }
    let along = |value: f64| if log_x { value.log10() } else { value };
    let mut sorted = curve
        .x
        .iter()
        .zip(&curve.y)
        .map(|(x, y)| (along(*x), *y))
        .filter(|(x, y)| x.is_finite() && y.is_finite())
        .collect::<Vec<_>>();
    sorted.sort_by(|left, right| left.0.total_cmp(&right.0));
    sorted.dedup_by(|right, left| right.0 == left.0);
    let at = along(x);
    let segment = match sorted.len() {
        0 => return None,
        1 => return Some(sorted[0].1),
        count => {
            let after = sorted.partition_point(|(x, _)| *x < at);
            after.clamp(1, count - 1)
        }
    };
    let ((left_x, left_y), (right_x, right_y)) = (sorted[segment - 1], sorted[segment]);
    Some(left_y + (right_y - left_y) * (at - left_x) / (right_x - left_x))
}

/// The space the parameters move in: a positive one's logarithm, any
/// other's value over its scale, each held to its range.
struct Space {
    log: Vec<bool>,
    low: Vec<f64>,
    high: Vec<f64>,
    scale: Vec<f64>,
}

impl Space {
    fn of(parameters: &[FitParameter]) -> Result<Self, CurveRunError> {
        for parameter in parameters {
            if !(parameter.low.is_finite()
                && parameter.high.is_finite()
                && parameter.low < parameter.high
                && parameter.value.is_finite())
            {
                return Err(CurveRunError::Request(format!(
                    "{} has no range to be fitted in.",
                    parameter.name
                )));
            }
        }
        Ok(Self {
            log: parameters.iter().map(|p| p.low > 0.0).collect(),
            low: parameters.iter().map(|p| p.low).collect(),
            high: parameters.iter().map(|p| p.high).collect(),
            scale: parameters
                .iter()
                .map(|p| p.value.abs().max((p.high - p.low) / 100.0))
                .collect(),
        })
    }

    /// Where the value `p` of parameter `at` stands, held to its range.
    fn to_u(&self, at: usize, p: f64) -> f64 {
        let p = p.clamp(self.low[at], self.high[at]);
        if self.log[at] {
            p.ln()
        } else {
            p / self.scale[at]
        }
    }

    /// The value of parameter `at` where it stands at `u`.
    fn to_p(&self, at: usize, u: f64) -> f64 {
        if self.log[at] {
            u.exp()
        } else {
            u * self.scale[at]
        }
    }

    fn values(&self, u: &[f64]) -> Vec<f64> {
        u.iter()
            .enumerate()
            .map(|(at, u)| self.to_p(at, *u))
            .collect()
    }

    /// The limits of parameter `at`'s range, where it stands.
    fn bounds(&self, at: usize) -> (f64, f64) {
        (self.to_u(at, self.low[at]), self.to_u(at, self.high[at]))
    }

    fn on_limit(&self, at: usize, u: f64) -> bool {
        let (low, high) = self.bounds(at);
        let near = 1.0e-6 * (high - low);
        u <= low + near || u >= high - near
    }

    /// Other starts for `free` than `start`: the middle of each one's
    /// range, and half way there.
    fn other_starts(&self, start: &[f64], free: &[usize]) -> Vec<Vec<f64>> {
        let mut middle = start.to_vec();
        let mut half = start.to_vec();
        for &at in free {
            let (low, high) = self.bounds(at);
            middle[at] = 0.5 * (low + high);
            half[at] = 0.5 * (start[at] + middle[at]);
        }
        vec![middle, half]
    }
}

fn dot(left: &[f64], right: &[f64]) -> f64 {
    left.iter()
        .zip(right)
        .map(|(left, right)| left * right)
        .sum()
}

/// The step that solves the damped normal equations
/// `(A + damping diag A) step = downhill`, Marquardt's scaling keeping the
/// step the same whatever each parameter's units; `None` where they have
/// no solution.
fn damped_step(normal: &[Vec<f64>], downhill: &[f64], damping: f64) -> Option<Vec<f64>> {
    let largest = (0..normal.len())
        .map(|k| normal[k][k])
        .fold(0.0_f64, f64::max);
    let mut damped = normal.to_vec();
    for (k, row) in damped.iter_mut().enumerate() {
        let diagonal = normal[k][k].max(largest * 1.0e-12).max(f64::MIN_POSITIVE);
        row[k] += damping * diagonal;
    }
    cholesky_solve(&damped, downhill)
}

/// The solution of `matrix x = rhs` for a symmetric positive definite
/// matrix; `None` where it is not one.
fn cholesky_solve(matrix: &[Vec<f64>], rhs: &[f64]) -> Option<Vec<f64>> {
    let n = rhs.len();
    let mut lower = vec![vec![0.0; n]; n];
    for row in 0..n {
        for column in 0..=row {
            let sum = matrix[row][column]
                - (0..column)
                    .map(|k| lower[row][k] * lower[column][k])
                    .sum::<f64>();
            if row == column {
                if sum <= 0.0 || !sum.is_finite() {
                    return None;
                }
                lower[row][row] = sum.sqrt();
            } else {
                lower[row][column] = sum / lower[column][column];
            }
        }
    }
    let mut forward = vec![0.0; n];
    for row in 0..n {
        let sum = rhs[row] - (0..row).map(|k| lower[row][k] * forward[k]).sum::<f64>();
        forward[row] = sum / lower[row][row];
    }
    let mut x = vec![0.0; n];
    for row in (0..n).rev() {
        let sum = forward[row] - (row + 1..n).map(|k| lower[k][row] * x[k]).sum::<f64>();
        x[row] = sum / lower[row][row];
    }
    Some(x)
}

/// Whether the points decide each parameter of `columns`, taken together
/// with those before it that they decide: each is let in where, with it,
/// a reading spread moves none of those let in by more than a factor of
/// two or its scale. Of two that move the points alike, the first is kept.
fn decided(columns: &[Vec<f64>]) -> Vec<bool> {
    let mut kept: Vec<usize> = Vec::new();
    let mut decided = vec![false; columns.len()];
    for (at, decides) in decided.iter_mut().enumerate() {
        let mut trial = kept.clone();
        trial.push(at);
        if spreads(columns, &trial)
            .is_some_and(|spreads| spreads.iter().all(|spread| READING_SPREAD * spread < LN_2))
        {
            kept = trial;
            *decides = true;
        }
    }
    decided
}

/// How far a unit spread of the points moves each of `chosen`: the square
/// root of each diagonal entry of the inverse of their normal matrix.
/// `None` where they move the points as one, or one moves them not at all.
fn spreads(columns: &[Vec<f64>], chosen: &[usize]) -> Option<Vec<f64>> {
    let normal = chosen
        .iter()
        .map(|&row| {
            chosen
                .iter()
                .map(|&column| dot(&columns[row], &columns[column]))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    (0..chosen.len())
        .map(|k| {
            let mut unit = vec![0.0; chosen.len()];
            unit[k] = 1.0;
            let inverse = cholesky_solve(&normal, &unit)?;
            (inverse[k] > 0.0 && inverse[k].is_finite()).then(|| inverse[k].sqrt())
        })
        .collect()
}
