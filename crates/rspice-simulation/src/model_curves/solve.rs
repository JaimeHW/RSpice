//! Solving a bench: each deck parsed as a run parses its deck, at each
//! temperature, and solved through the engine's cancellable entries.

use rspice_core::abort_signal::AbortSignal;
use rspice_core::analysis::AcResult;
use rspice_core::engine::TransientResult;
use rspice_core::netlist::{CardPlace, DcSweepSpec, StepCommand, StepSweep, StepTarget};

use super::fixtures::{self, Analysis, CardFacts, Plot, Run, Series};
use super::{Curve, CurveData, CurveLabel, CurvePane, CurveRequest, CurveRunError, CurveSet, deck};
use crate::error::SimulationError;

/// Points a linear sweep takes, its ends included.
const LINEAR_POINTS: f64 = 101.0;

/// One solve's answer, read by the bench's reader.
pub(super) enum Solved {
    /// Each point of a DC sweep: the swept value and the solution there.
    Dc(Vec<(f64, rspice_core::SimulationResult)>),
    /// Each value of a stepped parameter and the small-signal solution there.
    AcPoints(Vec<(f64, AcResult)>),
    /// A small-signal sweep over frequency.
    Ac(Vec<AcResult>),
    /// A transient's waveforms over time.
    Tran(Box<TransientResult>),
}

impl Solved {
    /// The swept values: the source's, the parameter's, the frequencies, or
    /// the times.
    pub(super) fn sweep(&self) -> Vec<f64> {
        match self {
            Self::Dc(points) => points.iter().map(|(value, _)| *value).collect(),
            Self::AcPoints(points) => points.iter().map(|(value, _)| *value).collect(),
            Self::Ac(points) => points.iter().map(|point| point.frequency).collect(),
            Self::Tran(result) => result.time.clone(),
        }
    }

    /// The voltage of `node` at every point.
    pub(super) fn v(&self, node: &str) -> Result<Vec<f64>, String> {
        let missing = || format!("The solution has no node {node}.");
        match self {
            Self::Dc(points) => points
                .iter()
                .map(|(_, result)| result.try_voltage_named(node).ok_or_else(missing))
                .collect(),
            Self::Tran(result) => {
                let index = result
                    .node_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case(node))
                    .ok_or_else(missing)?;
                let values = result.voltages.get(index).cloned().unwrap_or_default();
                if values.len() == result.time.len() {
                    Ok(values)
                } else {
                    Err(missing())
                }
            }
            Self::AcPoints(_) | Self::Ac(_) => Err(missing()),
        }
    }

    /// The current through the voltage source `branch` at every point,
    /// flowing into its positive terminal.
    pub(super) fn i(&self, branch: &str) -> Result<Vec<f64>, String> {
        let missing = || format!("The solution has no current through {branch}.");
        match self {
            Self::Dc(points) => points
                .iter()
                .map(|(_, result)| result.branch_current_named(branch).ok_or_else(missing))
                .collect(),
            Self::Tran(result) => {
                let index = result
                    .branch_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case(branch))
                    .ok_or_else(missing)?;
                let values = result
                    .branch_currents
                    .get(index)
                    .cloned()
                    .unwrap_or_default();
                if values.len() == result.time.len() {
                    Ok(values)
                } else {
                    Err(missing())
                }
            }
            Self::AcPoints(_) | Self::Ac(_) => Err(missing()),
        }
    }

    fn small_signal(&self) -> Vec<&AcResult> {
        match self {
            Self::AcPoints(points) => points.iter().map(|(_, point)| point).collect(),
            Self::Ac(points) => points.iter().collect(),
            Self::Dc(_) | Self::Tran(_) => Vec::new(),
        }
    }

    /// The small-signal voltage of `node` at every point.
    pub(super) fn vc(&self, node: &str) -> Result<Vec<num_complex::Complex64>, String> {
        self.small_signal()
            .into_iter()
            .map(|point| {
                point
                    .node_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case(node))
                    .and_then(|index| point.voltages.get(index).copied())
                    .ok_or_else(|| format!("The solution has no node {node}."))
            })
            .collect()
    }

    /// The small-signal current through the voltage source `branch`.
    fn ic(&self, branch: &str) -> Result<Vec<num_complex::Complex64>, String> {
        self.small_signal()
            .into_iter()
            .map(|point| {
                point
                    .branch_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case(branch))
                    .and_then(|index| point.currents.get(index).copied())
                    .ok_or_else(|| format!("The solution has no current through {branch}."))
            })
            .collect()
    }

    /// The capacitance the source `branch` drives, read at `frequency` under
    /// a unit small-signal drive.
    pub(super) fn capacitance(&self, branch: &str, frequency: f64) -> Result<Vec<f64>, String> {
        Ok(fixtures::capacitance_of(&self.ic(branch)?, frequency))
    }
}

/// One deck at one temperature: what [`run`] solves, in parallel where the
/// host has threads.
struct Job<'a> {
    run: &'a Run,
    temperature: Option<f64>,
}

/// The curves one job drew, each with the pane it belongs to.
type Drawn = Vec<(usize, Curve)>;

pub(super) fn run(
    request: &CurveRequest,
    abort: &dyn AbortSignal,
) -> Result<CurveSet, CurveRunError> {
    let model_text = deck::model_text(&request.model, abort)?;
    let biases = match &request.biases {
        Some(biases) => biases.clone(),
        None => {
            let facts = CardFacts::read(&request.model, &model_text, abort);
            let defaults = fixtures::defaults(request.fixture, request.model.device, &facts);
            match &request.datasheet {
                Some(datasheet) => datasheet.over(defaults),
                None => defaults,
            }
        }
    };
    if abort.is_aborted() {
        return Err(CurveRunError::Cancelled);
    }
    fixtures::check(request.fixture, &biases)?;
    let plots = request.fixture.panes();
    let runs = fixtures::bench(request.fixture, &request.model, &biases)?;
    let temperatures: Vec<Option<f64>> = if request.fixture.temperature_family() {
        biases.temperatures.iter().copied().map(Some).collect()
    } else {
        vec![None]
    };
    let jobs = runs
        .iter()
        .flat_map(|run| {
            temperatures
                .iter()
                .map(move |&temperature| Job { run, temperature })
        })
        .collect::<Vec<_>>();
    let title = format!(
        "RSpice {} of {}",
        request.fixture.title().to_lowercase(),
        request.model.name
    );
    let drawn = each(&jobs, |job| {
        solve_job(job, plots, &title, &model_text, abort)
    });

    // A pane is named by the analysis of the runs that drew it; one no run
    // drew, by the bench's first.
    let first = runs.first().map_or(
        rspice_results::analysis_type::AnalysisType::DcSweep,
        |run| run.analysis.kind(),
    );
    let device = request.model.device;
    let mut panes = plots
        .iter()
        .map(|plot| CurvePane {
            x: plot.x.axis_for(device),
            y: plot.y.axis_for(device),
            analysis: first,
            step: plot.step.map(|step| {
                (
                    step.named().shown_for(device).into_owned(),
                    step.unit.to_owned(),
                )
            }),
            curves: Vec::new(),
        })
        .collect::<Vec<_>>();
    for (job, curves) in jobs.iter().zip(drawn) {
        for (pane, curve) in curves? {
            if let Some(pane) = panes.get_mut(pane) {
                pane.analysis = job.run.analysis.kind();
                pane.curves.push(curve);
            }
        }
    }
    Ok(CurveSet {
        fixture: request.fixture,
        biases,
        panes,
    })
}

/// Solve one deck at one temperature, member by member of its family.
fn solve_job(
    job: &Job<'_>,
    plots: &[Plot],
    title: &str,
    model_text: &str,
    abort: &dyn AbortSignal,
) -> Result<Drawn, CurveRunError> {
    let run = job.run;
    let members: Vec<Option<f64>> = run.family.as_ref().map_or_else(
        || vec![None],
        |family| family.shown.iter().copied().map(Some).collect(),
    );
    // Every curve the deck would have drawn carries a failure that stops it
    // before any solve: one per member, in every pane of the bench.
    let failed = |message: String| -> Drawn {
        let message = without_bench_lines(&message);
        members
            .iter()
            .flat_map(|step| {
                let message = message.clone();
                (0..plots.len()).map(move |pane| {
                    (
                        pane,
                        Curve {
                            label: CurveLabel {
                                series: None,
                                step: *step,
                                temperature: job.temperature,
                            },
                            outcome: Err(message.clone()),
                        },
                    )
                })
            })
            .collect()
    };
    let source = deck::deck(title, model_text, &run.lines);
    let netlist = match parse(&source, job.temperature, abort) {
        Ok(netlist) => netlist,
        Err(SimulationError::Aborted) => return Err(CurveRunError::Cancelled),
        Err(error) => return Ok(failed(error.to_string())),
    };
    let engine = rspice_core::Engine::default().resolved_for_netlist(&netlist);
    let member_netlists = match &run.family {
        None => vec![(None, netlist)],
        Some(family) => {
            let command = StepCommand {
                target: StepTarget::Param,
                name: family.parameter.to_owned(),
                param_name: None,
                sweep: StepSweep::List(family.values.clone()),
            };
            match engine.step_netlists_for_command_with_abort(
                &netlist,
                &command,
                &family.values,
                abort,
            ) {
                Ok(stepped) => stepped
                    .into_iter()
                    .zip(&family.shown)
                    .map(|((_, netlist), shown)| (Some(*shown), netlist))
                    .collect(),
                Err(rspice_core::SimulationError::Aborted) => {
                    return Err(CurveRunError::Cancelled);
                }
                Err(error) => {
                    return Ok(failed(
                        SimulationError::from_engine(&engine, error).to_string(),
                    ));
                }
            }
        }
    };
    // Each member of the family is its own solve.
    let solved = each(&member_netlists, |(step, netlist)| {
        solve_member(job, plots, *step, netlist, abort)
    });
    let mut drawn = Drawn::new();
    for member in solved {
        drawn.extend(member?);
    }
    Ok(drawn)
}

/// An engine error without the cards it places: the lines and the part are
/// those of the bench the curve is measured on, which the reader never sees.
fn without_bench_lines(message: &str) -> String {
    let words = CardPlace::read_by(message).map_or(message, |(words, ..)| words);
    words
        .strip_prefix("line ")
        .and_then(|placed| placed.split_once(": "))
        .filter(|(line, _)| line.parse::<usize>().is_ok())
        .map_or(words, |(_, words)| words)
        .to_owned()
}

/// Solve one member of a family and read its curves off the solution.
fn solve_member(
    job: &Job<'_>,
    plots: &[Plot],
    step: Option<f64>,
    netlist: &rspice_core::Netlist,
    abort: &dyn AbortSignal,
) -> Result<Drawn, CurveRunError> {
    let run = job.run;
    let label = |series: Option<&'static str>| CurveLabel {
        series: series.map(str::to_owned),
        step,
        temperature: job.temperature,
    };
    let failed = |message: String| -> Drawn {
        let message = without_bench_lines(&message);
        (0..plots.len())
            .map(|pane| {
                (
                    pane,
                    Curve {
                        label: label(None),
                        outcome: Err(message.clone()),
                    },
                )
            })
            .collect()
    };
    let solved = match solve_analysis(&run.analysis, netlist, abort) {
        Ok(solved) => solved,
        Err(SimulationError::Aborted) => return Err(CurveRunError::Cancelled),
        Err(error) => return Ok(failed(error.to_string())),
    };
    Ok(match (run.read)(&solved) {
        Ok(series) => series
            .into_iter()
            .map(|Series { pane, series, x, y }| {
                (
                    pane,
                    Curve {
                        label: label(series),
                        outcome: Ok(finite(x, y)),
                    },
                )
            })
            .collect(),
        Err(message) => failed(message),
    })
}

/// `map` over every item: at once, on the pool the caller runs on, where the
/// host has threads; one after another in the browser.
pub(super) fn each<T: Sync, R: Send>(items: &[T], map: impl Fn(&T) -> R + Sync + Send) -> Vec<R> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use rayon::prelude::*;
        items.par_iter().map(map).collect()
    }
    #[cfg(target_arch = "wasm32")]
    {
        items.iter().map(map).collect()
    }
}

/// Parse `source` as a run parses its deck, at `temperature` where one is
/// given: written into the deck before it is read, so the model's own
/// temperature expressions see it, and set on what was read.
fn parse(
    source: &str,
    temperature: Option<f64>,
    abort: &dyn AbortSignal,
) -> Result<rspice_core::Netlist, SimulationError> {
    let source = match temperature {
        Some(temperature) => crate::netlist_preparation::source_with_run_temperature_with_abort(
            source,
            temperature,
            abort,
        )
        .map_err(|error| {
            if error.is_aborted() {
                SimulationError::Aborted
            } else {
                SimulationError::InvalidConfig(error.to_string())
            }
        })?,
        None => source.to_owned(),
    };
    let mut netlist = crate::netlist_preparation::parse_analysis_netlist_with_abort(
        &source,
        None,
        rspice_core::ResourceLimits::default(),
        &Default::default(),
        abort,
    )?;
    if let Some(temperature) = temperature {
        netlist.options.temp = Some(temperature);
    }
    Ok(netlist)
}

/// Solve `analysis` on `netlist` through the engine's cancellable entries.
fn solve_analysis(
    analysis: &Analysis,
    netlist: &rspice_core::Netlist,
    abort: &dyn AbortSignal,
) -> Result<Solved, SimulationError> {
    let engine = rspice_core::Engine::default().resolved_for_netlist(netlist);
    let translate = |error| SimulationError::from_engine(&engine, error);
    let linear = |from: f64, to: f64| (to - from) / (LINEAR_POINTS - 1.0);
    Ok(match analysis {
        Analysis::Dc { source, from, to } => Solved::Dc(
            engine
                .run_dc_sweep_with_abort(netlist, source, *from, *to, linear(*from, *to), abort)
                .map_err(translate)?,
        ),
        Analysis::DcList { source, values } => Solved::Dc(
            engine
                .run_dc_sweep2_spec_with_report_and_abort(
                    netlist,
                    source,
                    &DcSweepSpec::list(values.clone()),
                    None,
                    abort,
                )
                .map_err(translate)?
                .into_iter()
                .map(|point| (point.sweep_value, point.result))
                .collect(),
        ),
        Analysis::DcTemperature { from, to } => Solved::Dc(
            engine
                .run_dc_sweep_with_abort(netlist, "TEMP", *from, *to, linear(*from, *to), abort)
                .map_err(translate)?,
        ),
        Analysis::AcPoints {
            parameter,
            values,
            frequency,
        } => {
            let command = StepCommand {
                target: StepTarget::Param,
                name: (*parameter).to_owned(),
                param_name: None,
                sweep: StepSweep::List(values.clone()),
            };
            let stepped = engine
                .step_netlists_for_command_with_abort(netlist, &command, values, abort)
                .map_err(translate)?;
            // Each bias point is its own operating point and small-signal
            // solve.
            let points = each(&stepped, |(value, netlist)| {
                let point_engine = rspice_core::Engine::default().resolved_for_netlist(netlist);
                point_engine
                    .run_ac_with_abort(netlist, &[*frequency], abort)
                    .map_err(|error| SimulationError::from_engine(&point_engine, error))?
                    .into_iter()
                    .next()
                    .map(|answer| (*value, answer))
                    .ok_or_else(|| {
                        SimulationError::SolverError(
                            "The small-signal solve answered no frequency.".to_owned(),
                        )
                    })
            });
            Solved::AcPoints(points.into_iter().collect::<Result<_, _>>()?)
        }
        Analysis::Ac { frequencies } => Solved::Ac(
            engine
                .run_ac_with_abort(netlist, frequencies, abort)
                .map_err(translate)?,
        ),
        Analysis::Tran { stop, max_step } => Solved::Tran(Box::new(
            engine
                .run_tran_with_abort(netlist, *stop, *max_step, abort)
                .map_err(translate)?,
        )),
    })
}

/// The points of a curve both of whose coordinates are numbers.
fn finite(x: Vec<f64>, y: Vec<f64>) -> CurveData {
    let (x, y) = x
        .into_iter()
        .zip(y)
        .filter(|(x, y)| x.is_finite() && y.is_finite())
        .unzip();
    CurveData { x, y }
}
