//! The analysis a Run of a plan nobody has edited runs, chosen from the
//! sources the design places and written into the plan.
//!
//! A new project's plan holds a one-millisecond transient whatever the
//! drawing is, which shows a megahertz sine as a solid band, a 50 Hz mains
//! source for a twentieth of one period, and an AC-only source or a DC bias
//! as flat lines. The drawing already says what it wants: a source with only
//! an AC magnitude asks for an AC sweep; a pulse, sine or piecewise-linear
//! source asks for a transient long enough to see it repeat, five periods of
//! the slowest, and a pulse that fires once for five times its length;
//! anything else settles to an operating point.
//!
//! The plan stays Run's to choose until someone edits it, so each Run
//! chooses again from the drawing as it stands: a DC source switched to a
//! pulse after the first Run gets its transient on the next.

use crate::product::AnalysisInstanceId;
use rspice_app_state::state::{Component, ComponentType};
use rspice_app_state::workbench::app_state::design_history::SetupParts;
use rspice_app_state::workbench::app_state::model::Model;
use rspice_design::parameters::{carries_source_value, parse_params_string};
use rspice_design::stimulus_library::defaults::field_default;
use rspice_simulation_contract::analysis_draft::AnalysisDraft;
use rspice_simulation_contract::analysis_kind::AnalysisKind;
use rspice_simulation_contract::plan_model::SimulationPlan;
use rspice_vocabulary::quantity::{format_engineering_value, parse_engineering_value};
use std::collections::HashMap;

/// How many periods of the slowest source the first transient shows.
const PERIODS: f64 = 5.0;

/// How many output steps the first transient's stop time is divided into.
const STEPS: f64 = 1000.0;

/// What the first run of a plan nobody has edited runs.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum FirstRun {
    /// `source` carries an AC magnitude and no waveform in time.
    Ac { source: String },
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
}

/// The first run `components` ask for.
pub(crate) fn first_run<'a>(components: impl IntoIterator<Item = &'a Component>) -> FirstRun {
    let mut ac = None;
    let mut slowest: Option<(f64, &str, bool)> = None;
    for component in components {
        // A pulse that fires once is shown over five times its length.
        let span = period(component)
            .map(|period| (period, true))
            .or_else(|| one_pulse(component).map(|length| (length, false)));
        if let Some((span, repeats)) = span {
            if slowest.is_none_or(|(longest, _, _)| span > longest) {
                slowest = Some((span, component.name.as_str(), repeats));
            }
        } else if ac.is_none() && carries_only_an_ac_magnitude(component) {
            ac = Some(component.name.as_str());
        }
    }
    if let Some(source) = ac {
        return FirstRun::Ac {
            source: source.to_owned(),
        };
    }
    slowest.map_or(FirstRun::OperatingPoint, |(span, source, repeats)| {
        FirstRun::Transient {
            stop: PERIODS * span,
            source: source.to_owned(),
            repeats,
        }
    })
}

/// Whether an `.ac` run would drive `component` and nothing in time does: a
/// dedicated AC source, or a DC source whose `ac` parameter is set, which is
/// the test the netlist generator applies before it writes the `AC` field.
fn carries_only_an_ac_magnitude(component: &Component) -> bool {
    match component.kind {
        ComponentType::VoltageSourceAc | ComponentType::CurrentSourceAc => true,
        ComponentType::VoltageSource | ComponentType::CurrentSource => carries_source_value(
            parse_params_string(&component.params)
                .get("ac")
                .map(String::as_str),
        ),
        _ => false,
    }
}

/// A pulse's fields, any one of which set means its value is not read.
const PULSE: &[&str] = &["v1", "v2", "i1", "i2", "td", "tr", "tf", "pw", "per"];

/// How long one repeat of a pulse, sine or piecewise-linear source lasts, in
/// seconds, read as the netlist generator writes the source: a pulse train's
/// period (none for a pulse with no period, which fires once), a sine's 1/f
/// (1 MHz when none is set), and the span of a piecewise-linear table.
pub(super) fn period(component: &Component) -> Option<f64> {
    let params = parse_params_string(&component.params);
    let number = |keys: &[&str]| {
        keys.iter()
            .filter_map(|key| params.get(*key))
            .find(|raw| !raw.trim().is_empty())
            .and_then(|raw| parse_engineering_value(raw).ok())
    };
    let positional = |family: &str, index: usize, keys: &[&str]| {
        kept_in_value(component, &params, family, index, keys)
    };
    let seconds = match component.kind {
        ComponentType::VoltageSourcePulse | ComponentType::CurrentSourcePulse => {
            positional("PULSE", 6, PULSE).or_else(|| number(&["per", "period"]))
        }
        ComponentType::VoltageSourceSin | ComponentType::CurrentSourceSin => {
            const SIN: &[&str] = &["vo", "va", "io", "ia", "freq", "td", "theta", "phase"];
            positional("SIN", 2, SIN)
                .or_else(|| number(&["freq"]))
                .or(Some(1e6))
                .filter(|frequency| *frequency > 0.0)
                .map(|frequency| 1.0 / frequency)
        }
        ComponentType::VoltageSourcePwl | ComponentType::CurrentSourcePwl => {
            let table = params
                .get("pwl_data")
                .map(String::as_str)
                .filter(|table| !table.trim().is_empty())
                .unwrap_or(component.value.as_str());
            let table = table.trim();
            let table = table
                .strip_prefix("PWL(")
                .or_else(|| table.strip_prefix("pwl("))
                .map_or(table, |inner| inner.trim_end_matches(')'));
            table
                .split(|character: char| character.is_whitespace() || character == ',')
                .filter(|field| !field.is_empty())
                .step_by(2)
                .filter_map(|time| parse_engineering_value(time).ok())
                .filter(|time| time.is_finite())
                .reduce(f64::max)
        }
        _ => None,
    };
    seconds.filter(|seconds| seconds.is_finite() && *seconds > 0.0)
}

/// How long a pulse that fires once takes to end, in seconds: its delay,
/// rise, width and fall, a blank one read as the netlist generator writes
/// it. `None` for any other source.
fn one_pulse(component: &Component) -> Option<f64> {
    if !matches!(
        component.kind,
        ComponentType::VoltageSourcePulse | ComponentType::CurrentSourcePulse
    ) {
        return None;
    }
    let params = parse_params_string(&component.params);
    // PULSE(V1 V2 TD TR TF PW PER)
    let span: f64 = [("td", 2), ("tr", 3), ("tf", 4), ("pw", 5)]
        .into_iter()
        .map(|(key, index)| {
            kept_in_value(component, &params, "PULSE", index, PULSE)
                .or_else(|| {
                    params
                        .get(key)
                        .map(String::as_str)
                        .filter(|raw| !raw.trim().is_empty())
                        .or_else(|| field_default(component.kind, key))
                        .and_then(|raw| parse_engineering_value(raw).ok())
                })
                .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
                .unwrap_or(0.0)
        })
        .sum();
    (span > 0.0).then_some(span)
}

/// Field `index` of a waveform kept whole in the value, `SIN(0 1 1k)`, as a
/// source placed before its fields were parameters keeps it: the generator
/// writes that text as it stands when none of `keys` is set.
fn kept_in_value(
    component: &Component,
    params: &HashMap<String, String>,
    family: &str,
    index: usize,
    keys: &[&str],
) -> Option<f64> {
    if keys.iter().any(|key| params.contains_key(*key)) {
        return None;
    }
    let value = component.value.trim();
    let (head, rest) = value.split_once('(')?;
    if !head.trim().eq_ignore_ascii_case(family) {
        return None;
    }
    rest.trim_end_matches(')')
        .split(|character: char| character.is_whitespace() || character == ',')
        .filter(|field| !field.is_empty())
        .nth(index)
        .and_then(|field| parse_engineering_value(field).ok())
}

/// The plan a Run of an untouched plan runs, chosen from the design's
/// sources and left unapplied, and what the status line says of the choice.
/// It keeps the plan's revision when the plan already holds the choice.
/// `None` when someone has edited the plan or the design places nothing yet.
pub(crate) fn first_analysis_plan(model: &Model) -> Option<(SimulationPlan, String)> {
    let plan = model.sim_setup.stable_analysis_plan().ok()?;
    if !plan.is_untouched() {
        return None;
    }
    // The design the run starts from, not the sheet on screen: a reader
    // descended into a block still runs the testbench above it.
    let choice = {
        let root = model
            .workspace
            .simulation_root_schematic(&model.workspace.content.active_view, &model.schematic)?;
        let components = &root.document().components;
        if components.is_empty() {
            return None;
        }
        // A source following a stimulus, or one the test chooses a stimulus
        // for, asks for what that stimulus drives.
        let stimuli = model.test_stimuli();
        let testbench = model.plan_root_reference();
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
                format!("five times the length of {source}'s one pulse")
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
    Some((candidate, words))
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
            .filter(|run| run.find_analysis_by_source_instance(id).is_some())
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
pub(crate) fn choose_first_analysis(model: &mut Model) -> Option<(String, bool)> {
    let (candidate, words) = first_analysis_plan(model)?;
    let plan = model.sim_setup.stable_analysis_plan_mut().ok()?;
    if candidate.revision() == plan.revision() {
        return Some((words, false));
    }
    let step = model.setup_snapshot(SetupParts::ANALYSES);
    *model.sim_setup.stable_analysis_plan_mut().ok()? = candidate;
    model.record_setup_change("first analysis", step);
    Some((words, true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_app_state::state::Point;

    fn source(kind: ComponentType, name: &str, params: &str) -> Component {
        let mut component = Component::new(1, kind, Point::new(0, 0));
        name.clone_into(&mut component.name);
        params.clone_into(&mut component.params);
        component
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
