//! The analysis a Run of a plan nobody has edited runs, chosen from the
//! sources the design places and written into the plan.
//!
//! A new project's plan holds a one-millisecond transient whatever the
//! drawing is, which shows a megahertz sine as a solid band, a 50 Hz mains
//! source for a twentieth of one period, and an AC-only source or a DC bias
//! as flat lines. The drawing already says what it wants: a source with only
//! an AC magnitude asks for an AC sweep; a pulse, sine or piecewise-linear
//! source asks for a transient long enough to see it repeat, five periods of
//! the slowest, and a pulse that fires once for five times its length.
//! A file or unresolved timing asks the reader to set a stop time. Only a
//! static design settles to an operating point.
//!
//! The plan stays Run's to choose until someone edits it, so each Run
//! chooses again from the drawing as it stands: a DC source switched to a
//! pulse after the first Run gets its transient on the next.

use crate::product::AnalysisInstanceId;
use rspice_app_state::state::Component;
use rspice_app_state::workbench::app_state::design_history::SetupParts;
use rspice_app_state::workbench::app_state::model::Model;
use rspice_design::stimulus_library::resolved::{ResolvedSource, SourceTiming};
use rspice_simulation_contract::analysis_draft::AnalysisDraft;
use rspice_simulation_contract::analysis_kind::AnalysisKind;
use rspice_simulation_contract::plan_model::SimulationPlan;
use rspice_vocabulary::quantity::format_engineering_value;

/// How many periods of the slowest source the first transient shows.
const PERIODS: f64 = 5.0;

/// How many output steps the first transient's stop time is divided into.
const STEPS: f64 = 1000.0;

/// What the first run of a plan nobody has edited runs.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum FirstRun {
    /// `source` carries an AC magnitude and no waveform in time.
    Ac {
        source: String,
    },
    /// Five periods of `source`, the slowest pulse, sine or piecewise-linear
    /// source, or five lengths of a pulse that fires once: `stop` seconds.
    Transient {
        stop: f64,
        source: String,
        /// Whether `source` repeats, so `stop` is five of its periods rather
        /// than five lengths of its one pulse.
        repeats: bool,
    },
    /// Nothing on the drawing changes with time or frequency.
    OperatingPoint,
    NeedsStop {
        source: String,
    },
}

/// The first run `components` ask for.
pub(crate) fn first_run<'a>(components: impl IntoIterator<Item = &'a Component>) -> FirstRun {
    let mut ac = None;
    let mut slowest: Option<(f64, &str, bool)> = None;
    for component in components {
        if component.is_excluded_from_simulation() || !component.kind.is_source() {
            continue;
        }
        match ResolvedSource::new(component).timing() {
            SourceTiming::Waveform { span, repeats } => {
                if slowest.is_none_or(|(longest, _, _)| span > longest) {
                    slowest = Some((span, component.name.as_str(), repeats));
                }
            }
            SourceTiming::Ac => {
                ac.get_or_insert(component.name.as_str());
            }
            SourceTiming::NeedsStop => {
                return FirstRun::NeedsStop {
                    source: component.name.clone(),
                };
            }
            SourceTiming::Static => {}
        }
    }
    if let Some((span, source, repeats)) = slowest {
        FirstRun::Transient {
            stop: PERIODS * span,
            source: source.to_owned(),
            repeats,
        }
    } else if let Some(source) = ac {
        FirstRun::Ac {
            source: source.to_owned(),
        }
    } else {
        FirstRun::OperatingPoint
    }
}

/// Only a genuinely repeating source can explain a periodic run refusal.
pub(super) fn period(component: &Component) -> Option<f64> {
    match ResolvedSource::new(component).timing() {
        SourceTiming::Waveform {
            span,
            repeats: true,
        } => Some(span),
        _ => None,
    }
}

/// The plan a Run of an untouched plan runs, chosen from the design's
/// sources and left unapplied, and what the status line says of the choice.
/// It keeps the plan's revision when the plan already holds the choice.
/// `None` when someone has edited the plan or the design places nothing yet.
pub(crate) fn first_analysis_plan(
    model: &Model,
) -> Option<Result<(SimulationPlan, String), String>> {
    let plan = model.sim_setup.stable_analysis_plan().ok()?;
    if !plan.is_untouched() {
        return None;
    }
    // The design the run starts from, not the sheet on screen: a reader
    // descended into a block still runs the testbench above it.
    let choice = {
        let testbench = model.plan_root_reference();
        let root = model.workspace.schematic_of_root(
            &testbench,
            &model.workspace.content.active_view,
            &model.schematic,
        )?;
        let components = &root.document().components;
        if components.is_empty() {
            return None;
        }
        // A source following a stimulus, or one the test chooses a stimulus
        // for, asks for what that stimulus drives.
        let stimuli = model.test_stimuli();
        let driven = components
            .iter()
            .map(|component| stimuli.driven(Some(&testbench), component))
            .collect::<Vec<_>>();
        first_run(driven.iter().map(|component| &**component))
    };
    // Every step lands on a copy, and only a copy that took them all becomes
    // the plan: a refused step leaves the plan as it was.
    let mut candidate = plan.clone();
    let words = match &choice {
        FirstRun::NeedsStop { source } => {
            return Some(Err(format!(
                "Set the transient stop time in Setup before running. The duration of {source} cannot be determined from the drawing."
            )));
        }
        FirstRun::Transient {
            stop,
            source,
            repeats,
        } => {
            let stop_text = format_engineering_value(*stop);
            let step_text = format_engineering_value(stop / STEPS);
            let transient = only(&mut candidate, AnalysisKind::Transient, model)?;
            let holds = candidate.instance(transient).is_some_and(|instance| {
                matches!(instance.draft(), AnalysisDraft::Transient(setup)
                    if setup.stop == stop_text && setup.step == step_text)
            });
            if !holds {
                candidate
                    .edit(transient, |draft| {
                        if let AnalysisDraft::Transient(setup) = draft {
                            setup.stop.clone_from(&stop_text);
                            setup.step = step_text;
                        }
                    })
                    .ok()?;
            }
            let shown = if *repeats {
                format!("five periods of {source}")
            } else {
                format!("based on the timing of {source}")
            };
            format!(
                "Run chose Transient, {}: {shown}. The Setup tab changes it.",
                rspice_results::verification::format_bound(*stop, "s")
            )
        }
        FirstRun::Ac { source } => {
            only(&mut candidate, AnalysisKind::Ac, model)?;
            format!(
                "Run chose an AC sweep: {source} carries an AC magnitude. The Setup tab changes it."
            )
        }
        FirstRun::OperatingPoint => {
            only(&mut candidate, AnalysisKind::OperatingPoint, model)?;
            "Run chose an operating point: no source changes with time. The Setup tab changes it."
                .to_owned()
        }
    };
    candidate.keep_untouched();
    Some(Ok((candidate, words)))
}

/// Make the one analysis of `kind`, with what it reads, all `plan` runs:
/// the one the plan holds, else a new one, and every other analysis
/// removed, its retirement keeping the runs of it `model` holds. Its
/// identity.
fn only(
    plan: &mut SimulationPlan,
    kind: AnalysisKind,
    model: &Model,
) -> Option<AnalysisInstanceId> {
    let kept = match plan
        .instances()
        .iter()
        .find(|instance| instance.kind() == kind)
    {
        Some(instance) => instance.id(),
        None => {
            let (inserted, _) = plan.insert(kind).ok()?;
            // A sweep linearizes about an operating point, which the plan
            // binds to it.
            plan.repair_dependencies(inserted).ok()?;
            inserted
        }
    };
    let reads = plan
        .instance(kept)?
        .dependencies()
        .iter()
        .map(|dependency| dependency.target())
        .collect::<Vec<_>>();
    // An analysis comes after the ones it reads, so the last goes first.
    let others = plan
        .instances()
        .iter()
        .rev()
        .map(|instance| instance.id())
        .filter(|id| *id != kept && !reads.contains(id))
        .collect::<Vec<_>>();
    for id in others {
        let ran = model
            .simulation
            .retained
            .runs
            .iter()
            .filter(|run| run.analyses_by_authored_instance(id).next().is_some())
            .map(|run| run.run_id)
            .collect();
        plan.remove(id, ran).ok()?;
    }
    Some(kept)
}

/// Choose the analysis when nobody has edited the active plan, and write it
/// into the plan as one step the reader can undo when it changes the plan.
/// Returns what the status line says of the choice, with whether it changed
/// the plan, or `None` when someone has edited the plan or the design places
/// nothing yet.
pub(crate) fn choose_first_analysis(model: &mut Model) -> Option<Result<(String, bool), String>> {
    let (candidate, words) = match first_analysis_plan(model)? {
        Ok(plan) => plan,
        Err(reason) => return Some(Err(reason)),
    };
    let plan = model.sim_setup.stable_analysis_plan_mut().ok()?;
    if candidate.revision() == plan.revision() {
        return Some(Ok((words, false)));
    }
    let step = model.setup_snapshot(SetupParts::ANALYSES.and(SetupParts::PLAN_DATA));
    *model.sim_setup.stable_analysis_plan_mut().ok()? = candidate;
    for changed in model
        .workspace
        .content
        .forget_absent_analyses(&model.sim_setup)
    {
        model.record(
            crate::diagnostics::LogSeverity::Warning,
            crate::diagnostics::LogSource::Plan,
            changed,
        );
    }
    model.record_setup_change("first analysis", step);
    Some(Ok((words, true)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_app_state::state::{ComponentType, Point};

    fn source(kind: ComponentType, name: &str, params: &str) -> Component {
        let mut component = Component::new(1, kind, Point::new(0, 0));
        name.clone_into(&mut component.name);
        params.clone_into(&mut component.params);
        component
    }

    #[test]
    fn a_time_varying_source_never_disappears_behind_an_ac_or_dc_default() {
        let ac = source(ComponentType::CurrentSourceAc, "IAC", "");
        assert!(matches!(first_run([&ac]), FirstRun::Ac { .. }));
        for (kind, expected) in [
            (ComponentType::VoltageSourceExp, 5e-6),
            (ComponentType::CurrentSourcePwl, 10e-6),
            (ComponentType::VoltageSourcePrbs, 8e-7),
            (ComponentType::CurrentSourceMultiTone, 5e-6),
        ] {
            let drive = source(kind, "drive", "");
            let FirstRun::Transient { stop, .. } = first_run([&ac, &drive]) else {
                panic!("{kind:?} should produce a transient");
            };
            assert!((stop - expected).abs() < expected * 1e-9, "{kind:?} {stop}");
        }
        for drive in [
            source(
                ComponentType::VoltageSourcePwlFile,
                "drive",
                "file=test.txt",
            ),
            source(ComponentType::VoltageSourceSin, "drive", "freq={f}"),
            source(ComponentType::CurrentSourceExp, "drive", "tau1={delay}"),
            source(ComponentType::VoltageSourceMultiTone, "drive", "tones=bad"),
        ] {
            assert!(matches!(first_run([&drive]), FirstRun::NeedsStop { .. }));
        }
    }

    #[test]
    fn the_slowest_periodic_source_sets_five_periods() {
        let fast = source(ComponentType::VoltageSourceSin, "V1", "freq=10k");
        let slow = source(ComponentType::VoltageSourcePulse, "V2", "per=1m pw=500u");
        let FirstRun::Transient {
            stop,
            source,
            repeats,
        } = first_run([&fast, &slow])
        else {
            panic!("a periodic source asks for a transient");
        };
        assert_eq!(source, "V2");
        assert!(repeats, "a pulse train repeats");
        assert!((stop - 5e-3).abs() < 1e-12, "{stop}");
    }

    #[test]
    fn a_source_reads_its_period_as_the_netlist_writes_it() {
        // A fresh sine runs at the generator's 1 MHz, a pulse with no period
        // fires once and lasts its delay, edges and width (1n + 1u + 1n here),
        // a table lasts its last time, and a waveform kept in the value is
        // read from the value.
        let cases = [
            (source(ComponentType::VoltageSourceSin, "V1", ""), 5e-6),
            (
                source(ComponentType::CurrentSourcePulse, "I1", "pw=1u"),
                5.01e-6,
            ),
            (
                source(
                    ComponentType::VoltageSourcePwl,
                    "V3",
                    &rspice_design::parameters::format_params_string(
                        &[("pwl_data".to_owned(), "0 0 1m 1 3m 0".to_owned())].into(),
                    ),
                ),
                15e-3,
            ),
        ];
        for (component, expected) in cases {
            let FirstRun::Transient { stop, .. } = first_run([&component]) else {
                panic!("{} asks for a transient", component.name);
            };
            assert!(
                (stop - expected).abs() < expected * 1e-9,
                "{}: {stop}",
                component.name
            );
        }
        let mut legacy = source(ComponentType::VoltageSourceSin, "V4", "");
        "SIN(0 1 50)".clone_into(&mut legacy.value);
        let FirstRun::Transient { stop, .. } = first_run([&legacy]) else {
            panic!("a sine kept in the value asks for a transient");
        };
        assert!((stop - 0.1).abs() < 1e-12, "{stop}");
        // A pulse that fires once has no period, so a periodic analysis is
        // never told it repeats.
        assert_eq!(
            period(&source(ComponentType::CurrentSourcePulse, "I1", "pw=1u")),
            None
        );
        let mut once = source(ComponentType::VoltageSourcePulse, "V5", "");
        "PULSE(0 1 1u 1n 1n 2u)".clone_into(&mut once.value);
        assert_eq!(period(&once), None);
        let FirstRun::Transient { stop, repeats, .. } = first_run([&once]) else {
            panic!("a pulse kept in the value asks for a transient");
        };
        assert!((stop - 5.0 * 3.002e-6).abs() < 1e-15, "{stop}");
        assert!(!repeats, "a pulse with no period fires once");
    }

    #[test]
    fn an_ac_only_source_asks_for_an_ac_sweep_and_a_dc_bias_for_an_operating_point() {
        let ac = source(ComponentType::VoltageSourceAc, "VAC", "");
        let dc = source(ComponentType::VoltageSource, "VDD", "");
        assert_eq!(
            first_run([&dc, &ac]),
            FirstRun::Ac {
                source: "VAC".to_owned()
            }
        );
        assert_eq!(first_run([&dc]), FirstRun::OperatingPoint);
        let biased = source(ComponentType::VoltageSource, "VIN", "ac=1");
        assert_eq!(
            first_run([&dc, &biased]),
            FirstRun::Ac {
                source: "VIN".to_owned()
            }
        );
        // An AC field on a pulse does not make it AC-only: it still repeats.
        let pulse = source(ComponentType::VoltageSourcePulse, "VCLK", "per=1u ac=1");
        assert!(matches!(first_run([&pulse]), FirstRun::Transient { .. }));
    }
}
