//! Showing a result signal on the schematic: the conductor of a net's
//! voltage, the part a current flows through, or the pin a current is read
//! at. Every Results surface that names a signal (a data-browser row, the
//! inspector's selected trace, a run's analyses in Run details, a noise
//! contributor) takes this one route, so a signal reaches its place in one
//! action from wherever the reader found it.

use rspice_app_workbench::workbench::framework::requests::{Drain, Request};
use rspice_schematic_editor::view::cross_probe::{self, LocateSignalError};

use crate::product::DatasetId;
use crate::state::{InstancePath, SimulationRun};
use crate::workbench::app_state::Model;
use crate::workbench::documents::result_document::ResultsParts;
use crate::workbench::framework::command_registry::ids;
use crate::workbench::framework::feature::Execute;
use crate::workbench::framework::requests::PromptAfterCommands;
use crate::workbench::state::Workspace;

/// Land the Design canvas on the occurrence `scope` names, as the engine
/// spells it, and show `signal` there. Raised for a signal read in another
/// occurrence than the tab in front, and answered by the shell straight after
/// the call that raised it, since only Design ascends and descends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShowSignalOnSchematic {
    pub signal: String,
    pub scope: InstancePath,
    /// What the status line says the selection was made from: the signal
    /// itself, or the result row that names it.
    pub from: String,
}

impl Request for ShowSignalOnSchematic {
    const DRAIN: Drain = Drain::AfterContribution;
}

/// Whether the open drawing is still the one `run` was made from. A run that
/// kept no receipt, as an imported one, names no revision to compare.
pub fn drawing_is_as_run(model: &Model, run: &SimulationRun) -> bool {
    model.result_mapping_is_current() && project_is_as_run(model, run)
}

fn project_is_as_run(model: &Model, run: &SimulationRun) -> bool {
    run.prepared_receipt().is_none_or(|receipt| {
        receipt.project_revision() == model.workspace.content.project.revision()
    })
}

/// Why `name`, a signal of the run `dataset`, cannot be shown on the
/// schematic now, read without selecting anything, so a row that would show
/// it greys with this sentence before it is pressed: it is computed from
/// other signals, the drawing changed since the run, or the drawing has no
/// conductor or part by its name. A signal read in another occurrence is
/// answered there.
pub fn locate_refusal(model: &Model, dataset: DatasetId, name: &str) -> Option<String> {
    let signal = cross_probe::source_signal(name);
    if !cross_probe::locates_on_schematic(signal) {
        return Some(LocateSignalError::NotANet.message(name));
    }
    let Some(run) = model
        .simulation
        .retained
        .runs
        .iter()
        .find(|run| run.dataset_id == dataset)
    else {
        return Some("This signal is no longer in its run.".to_owned());
    };
    let elsewhere = model.signal_read_elsewhere(signal);
    let as_run = if elsewhere.is_some() {
        project_is_as_run(model, run)
    } else {
        drawing_is_as_run(model, run)
    };
    if !as_run {
        return Some(if model.simulation.source.cross_probe.is_populated() {
            LocateSignalError::NoCurrentMap.message(name)
        } else {
            format!("The schematic has not been run yet. Run it to show {name} on it.")
        });
    }
    if let Some(scope) = elsewhere {
        // Its scope is spelled by written instance names, `xamp` for a cell
        // drawn `amp`, and the run says which it drew.
        let receipt = run.prepared_receipt()?;
        let drawn = receipt
            .hierarchy_map()
            .iter()
            .filter_map(|row| InstancePath::parse(row.occurrence()).ok())
            .collect::<Vec<_>>();
        return (!scope.is_root() && scope.resolve_drawn(&drawn).is_none())
            .then(|| format!("{name} is read inside {scope}, which this run did not draw."));
    }
    if cross_probe::probed_device(signal).is_some() {
        return model
            .locate_signal_device(signal)
            .err()
            .map(|error| error.message(name));
    }
    let net = cross_probe::wrapped_signal_name(signal, 'V')?;
    let leaf = crate::state::ProbeTarget::parse(net)
        .map(|probe| probe.leaf)
        .unwrap_or_else(|_| net.to_owned());
    (!model.drawing_draws_net(&leaf))
        .then(|| format!("No sheet of this drawing has a conductor named {leaf}."))
}

/// Show `name`, a signal of the run `dataset`, where the drawing carries it,
/// selected and centred, and open Design there. A signal read on another
/// sheet brings that sheet forward; one read in another occurrence takes the
/// canvas to that occurrence first. The status line says what was selected,
/// or why nothing was, in which case the reader stays where they are.
pub fn show_signal_on_schematic(
    state: &mut ResultsParts<'_>,
    dataset: DatasetId,
    name: &str,
) -> Result<(), String> {
    show_on_schematic(state, dataset, name, name)
}

/// Show the part a noise contributor of the run `dataset` names as a current
/// probe of it shows it: selected, centred, and brought forward from wherever
/// it is drawn.
pub fn show_noise_contributor_on_schematic(
    state: &mut ResultsParts<'_>,
    dataset: DatasetId,
    device: &str,
) -> Result<(), String> {
    show_on_schematic(
        state,
        dataset,
        &format!("I({device})"),
        &format!("the noise of {device}"),
    )
}

/// Show what `name` locates, saying it was selected `from` what the reader
/// acted on.
fn show_on_schematic(
    state: &mut ResultsParts<'_>,
    dataset: DatasetId,
    name: &str,
    from: &str,
) -> Result<(), String> {
    if let Some(refusal) = locate_refusal(state.model, dataset, name) {
        return Err(refusal);
    }
    let signal = cross_probe::source_signal(name);
    if let Some(scope) = state.model.signal_read_elsewhere(signal) {
        state.workbench.outbox.push(ShowSignalOnSchematic {
            signal: signal.to_owned(),
            scope,
            from: from.to_owned(),
        });
        return Ok(());
    }
    let place = state
        .model
        .select_signal_on_drawing(signal)
        .map_err(|error| error.message(from))?;
    if state.workbench.workspace != Workspace::Design {
        state.workbench.outbox.push(Execute(ids::DESIGN_WORKSPACE));
    }
    state
        .workbench
        .outbox
        .push(PromptAfterCommands(place.message(from)));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{AnalysisResult, AnalysisType, Point, RetainedTrace, Wire};
    use crate::workbench::documents::result_document::ResultsTestHost;

    /// The magnitude and the phase of a voltage are read on its net, so both
    /// are shown there; once the drawing has changed, every one of the run's
    /// signals says so.
    #[test]
    fn a_magnitude_and_a_phase_are_shown_where_their_signal_is_read() {
        let mut host = ResultsTestHost::default();
        let (a, b) = (Point::new(0, 0), Point::new(40, 0));
        let mut run = SimulationRun::new(1);
        let dataset = run.dataset_id;
        let trace = |name: &str| RetainedTrace::new(name, vec![1.0, 10.0], vec![1.0, 0.5], "");
        run.add_analysis(
            AnalysisResult::new(1, AnalysisType::Ac, "AC")
                .with_waveforms(vec![trace("|V(out)|"), trace("phase(V(out))")]),
        );
        host.model.simulation.retained.runs = vec![run].into();
        let refusal =
            |host: &ResultsTestHost, name: &str| locate_refusal(&host.model, dataset, name);
        assert_eq!(
            refusal(&host, "|V(out)|").as_deref(),
            Some("The schematic has not been run yet. Run it to show |V(out)| on it.")
        );

        let drawing = host.model.schematic.document_mut_for_test();
        drawing.wires.push(Wire::new(91, vec![a, b]));
        host.model.simulation.source.cross_probe.update(
            host.model.workspace.content.active_view.clone(),
            [(a, "OUT".to_owned()), (b, "OUT".to_owned())].into(),
            [("OUT".to_owned(), vec![a, b])].into(),
            Default::default(),
            host.model.schematic.topology_version(),
        );
        for name in ["V(out)", "|V(out)|", "phase(V(out))"] {
            assert_eq!(refusal(&host, name), None, "{name}");
        }
        assert!(
            refusal(&host, "|V(out)-V(in)|").is_some_and(|why| why.contains("computed from")),
            "a difference is read on no one net"
        );
        show_signal_on_schematic(&mut host.results_parts(), dataset, "phase(V(out))")
            .expect("it is drawn");
        let selected = &host.model.schematic.session.editor.selection.wires;
        assert!(selected.contains(&91));

        let elsewhere = vec![Point::new(80, 0), Point::new(120, 0)];
        host.model.schematic.add_wire(elsewhere);
        for name in ["V(out)", "|V(out)|"] {
            assert_eq!(
                refusal(&host, name),
                Some(format!(
                    "The schematic changed since this run. Run again to show {name} on it."
                ))
            );
        }
    }
}
