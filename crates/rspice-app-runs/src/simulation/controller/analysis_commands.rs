//! Select application context for the runtime's analysis directive writer.

use super::*;

impl SimulationController {
    /// The engine directive one frozen draft emits. `model` supplies live
    /// circuit context and the projected prerequisite closure where needed.
    pub fn analysis_draft_directive(
        &self,
        model: &Model,
        draft: &crate::simulation::plan::AnalysisDraft,
    ) -> Result<String, String> {
        let state = &analysis_inputs(model);
        let spec = rspice_simulation::analysis_preparation::analysis_draft_spec(state, draft)?;
        let line = rspice_simulation::analysis_preparation::analysis_spec_to_spice_line(
            state, draft, &spec,
        )?;
        // An operating point's bias files are stated under its `.op`, as the
        // cards LTspice names them with.
        Ok(match &spec {
            crate::simulation::multi_run::AnalysisSpec::DcOp { bias_files, .. }
                if !bias_files.is_empty() =>
            {
                std::iter::once(line)
                    .chain(bias_files.cards())
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            _ => line,
        })
    }
}
