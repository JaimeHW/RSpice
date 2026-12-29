//! Export kept trials and Import kept trials: the trials a Monte Carlo run
//! kept for resume, carried from one project to another.
//!
//! The file holds the campaign the trials were drawn for and the run's
//! record with every sample in it. An import whose campaign is the one the
//! plan's Monte Carlo run draws joins the run history, as a result import
//! does; the next run of that campaign adopts its trials exactly as it
//! adopts those a run of this project kept, and compares the deck the
//! trials were drawn over as it does for those.

use rspice_app_state::workbench::app_state::model::Model;
use rspice_formats::kept_trials;
use rspice_results::number_format::grouped_count;
use rspice_results::provenance::{AnalysisResultProvenance, AnalysisResultSourceDomain};
use rspice_results::run::SimulationRunLifecycle;
use rspice_results::run_receipt::SimulationRunProvenance;
use rspice_simulation_contract::run_set::RunMode;
use rspice_vocabulary::run_log::RunLogLine;

use crate::diagnostics::{LogSeverity, LogSource};
use crate::state::{AnalysisResult, SimulationRun};

pub use kept_trials::EXTENSION;

/// The kept-trials file of `run`: the campaign it kept its trials for, and
/// its record with every sample written into it, since the project the file
/// is read in has none of this project's results store. Refused where the
/// run kept no trials for resume, or is still running.
pub fn export(run: &SimulationRun) -> Result<String, String> {
    let campaign = run
        .facts
        .as_ref()
        .and_then(|facts| facts.monte_carlo.as_ref())
        .ok_or_else(|| format!("{} kept no trials for resume.", run.name()))?;
    if matches!(
        run.lifecycle,
        SimulationRunLifecycle::Preparing
            | SimulationRunLifecycle::Running
            | SimulationRunLifecycle::Cancelling
    ) {
        return Err(format!(
            "{} is still running; its trials can be exported once it ends.",
            run.name()
        ));
    }
    let mut held = run.clone();
    for analysis in &mut held.data.analyses {
        for trace in &mut analysis.waveforms {
            let waveform = trace.as_mut();
            waveform.x.make_mut();
            waveform.y.make_mut();
            if let Some(complex) = waveform.complex.as_mut() {
                complex.real.make_mut();
                complex.imag.make_mut();
            }
        }
    }
    kept_trials::encode(
        campaign,
        rspice_formats::project_results::ProjectSimulationRun::from(&held),
    )
}

/// Read the kept-trials file `text`, named `name`, into `model`'s run
/// history, where its campaign is the one the plan's Monte Carlo run draws.
/// Says what was imported. Refused, with nothing changed, where the plan's
/// run does not retain its trials for resume, the file is not one of kept
/// trials, or its campaign is another: the refusal names each part of the
/// campaign that differs.
pub fn import(model: &mut Model, name: &str, text: &str) -> Result<String, String> {
    let setup = &model.sim_setup.run_set;
    if setup.mode != RunMode::MonteCarlo || !setup.monte_carlo.retain_trials {
        return Err(
            "Only a Monte Carlo run that retains its trials for resume adopts kept trials; \
             turn on Retain trials for resume first."
                .to_owned(),
        );
    }
    let file = kept_trials::decode(text)?;
    if let Some(unlike) = setup.monte_carlo.unlike(&file.campaign) {
        return Err(unlike);
    }
    let mut kept = rspice_app_services::io::restore_project_run(file.run)
        .map_err(|error| format!("The file's run could not be read: {error}"))?;
    let mut trials: Vec<u64> = kept
        .analyses
        .iter()
        .filter_map(|analysis| Some(analysis.provenance()?.pvt_point()?.trial()?.number))
        .collect();
    trials.sort_unstable();
    trials.dedup();
    if trials.is_empty() {
        return Err("The file keeps no trial of its campaign.".to_owned());
    }
    let analyses = std::mem::take(&mut kept.data.analyses)
        .into_iter()
        .map(unclassified)
        .collect::<Result<Vec<_>, _>>()?;

    let previous = model.simulation.clone();
    model.hold_document_datasets();
    let added = (|| {
        let run = model.simulation.start_imported_run()?;
        run.job_id = None;
        run.execution_target = None;
        run.label = format!("Imported \u{00b7} {name}");
        run.facts = kept.facts.clone();
        run.log = kept.log.clone();
        for analysis in analyses {
            run.keep_analysis(analysis);
        }
        run.restore_provenance(SimulationRunProvenance::LegacyPreparedUnclassified)?;
        // Reading the file solved nothing, so the import takes no time.
        run.restore_lifecycle(SimulationRunLifecycle::Imported, 0.0)?;
        run.log.push(RunLogLine {
            unix_ms: crate::time_compat::checked_unix_time_ms().unwrap_or_default(),
            severity: LogSeverity::Info,
            source: LogSource::Studio,
            message: format!(
                "Imported from {name}: the {} trials {} kept for its Monte Carlo campaign. They \
                 were not simulated in this project.",
                grouped_count(trials.len()),
                kept.name()
            ),
        });
        Ok::<_, String>(run.id)
    })();
    let id = match added {
        Ok(id) => id,
        Err(error) => {
            model.simulation = previous;
            return Err(format!(
                "The trials could not be added to the run history: {error}"
            ));
        }
    };
    model.simulation.complete_run();
    model.record_dropped_runs();
    Ok(format!(
        "Imported {} kept trials from {name} as Run {id}; the next run of this campaign adopts \
         them rather than solving them again.",
        trials.len()
    ))
}

/// `analysis` as a result whose task another project's plan prepared: its
/// identity, plan revision, snapshot and point kept, its origin left
/// unclassified, since no plan of this project prepared it.
fn unclassified(analysis: AnalysisResult) -> Result<AnalysisResult, String> {
    let Some(kept) = analysis.provenance().cloned() else {
        return Err(format!(
            "{} names no task a run solved it for.",
            analysis.label
        ));
    };
    let provenance = AnalysisResultProvenance::new_with_authored_source_domain(
        AnalysisResultSourceDomain::LegacyUnclassified,
        kept.source_instance_id(),
        kept.authored_source_instance_id(),
        kept.source_revision(),
        kept.prepared_snapshot_digest(),
        kept.dependency_ids().to_vec(),
    )
    .and_then(|provenance| provenance.with_transient_state(kept.transient_state().cloned()))
    .and_then(|provenance| provenance.with_family_member(kept.family_member().cloned()))?
    .with_pvt_point(kept.pvt_point().cloned());
    Ok(analysis.with_provenance(provenance))
}
