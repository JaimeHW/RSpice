//! Check a trial journal a Monte Carlo request carries against the
//! population its fully materialized point prepares.
use super::*;

fn invalid(message: impl Into<String>) -> PreparationError {
    PreparationError::new(PreparationStage::AnalysisPlan, message)
}

pub(super) fn check_resumes(
    tasks: &[PreparedTask],
    source: &str,
    data_files: &crate::data_files::PreparedDataFiles,
    context: crate::engine_services::ServiceContext<'_>,
) -> Result<(), PreparationError> {
    // Reading a population builds its task's deck, which reads the run's data
    // files as its solve will: held from the first such build on.
    let mut held_data_files = None;
    for task in tasks {
        PreparationError::check_abort(context.abort)?;
        let options = &task.task.spec_options;
        let Some(direct) = options
            .mc_checkpoint
            .as_ref()
            .and_then(|request| request.resume.as_ref())
        else {
            continue;
        };
        let AnalysisSpec::MonteCarlo {
            variation_source, ..
        } = task.task.spec
        else {
            return Err(invalid("A checkpoint input requires a Monte Carlo task"));
        };
        if held_data_files.is_none() {
            held_data_files =
                Some(data_files.hold(context.limits).map_err(|error| {
                    PreparationError::new(PreparationStage::SourceChecks, error)
                })?);
        }
        let population = crate::study::monte_carlo::prepared_population_identity_with_context(
            options.study_base.as_ref(),
            options.mc_histogram_bins.unwrap_or(20),
            variation_source,
            options.mc_statistics.as_ref(),
            task.executable_netlist_override
                .as_deref()
                .unwrap_or(source),
            task.execution_environment.clone(),
            context,
        )
        .map_err(|error| {
            PreparationError::from_simulation(
                PreparationStage::AnalysisPlan,
                &format!("{} checkpoint compatibility", task.label),
                error,
            )
        })?;
        if direct
            .decode_with_limits(context.limits, context.abort)
            .map_err(|error| {
                PreparationError::from_simulation(
                    PreparationStage::AnalysisPlan,
                    "Checkpoint input",
                    error,
                )
            })?
            .population_identity()
            != population
        {
            return Err(invalid(format!(
                "{} checkpoint does not match the prepared trial population",
                task.label
            )));
        }
    }
    Ok(())
}
