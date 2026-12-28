//! A solved operating point saved to the bias file its analysis names.
//!
//! Preparation placed the file in the design's folder. The text is
//! built while the raw result is at hand and written only once the run has
//! kept the result, as a Touchstone export is.

use super::*;

pub(super) struct PreparedBiasSave {
    path: std::path::PathBuf,
    contents: String,
}

impl SimulationController {
    /// The bias file the completed operating point saves to, when its
    /// analysis names one. `design`, the design's file, names the design in
    /// the file's header.
    pub(super) fn prepare_bias_save(
        &self,
        result: &crate::simulation::SimulationResult,
        design: Option<&std::path::Path>,
    ) -> Option<PreparedBiasSave> {
        let Some(crate::simulation::multi_run::AnalysisSpec::DcOp { bias_files, .. }) =
            self.current_spec.as_ref()
        else {
            return None;
        };
        let path = bias_files.save.as_ref()?.path.as_deref()?;
        let crate::simulation::SimulationResult::DcOp(point) = result else {
            return None;
        };
        let circuit = design.map_or_else(
            || "untitled".to_owned(),
            |design| design.display().to_string(),
        );
        Some(PreparedBiasSave {
            path: path.into(),
            contents: rspice_simulation::preparation::bias_files::saved_text(point, &circuit),
        })
    }

    /// Write the file, and name it among the run's outputs.
    pub(super) fn commit_bias_save(
        &self,
        model: &mut Model,
        export_io: &(impl ExportWorkflowIo + ?Sized),
        prepared: PreparedBiasSave,
    ) {
        match export_io.write_text_file(&prepared.path, &prepared.contents) {
            Ok(()) => self.run_line(
                model,
                LogSeverity::Info,
                format!("Saved the operating point to {}", prepared.path.display()),
            ),
            Err(error) => self.run_line(
                model,
                LogSeverity::Warning,
                format!(
                    "The operating point was not saved to {}: {error}",
                    prepared.path.display()
                ),
            ),
        }
    }
}
