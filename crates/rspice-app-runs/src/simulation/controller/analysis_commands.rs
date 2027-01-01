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
        let settings = model.settings_in_force();
        let state = &analysis_inputs_under(model, &settings);
        let (draft, unreadable) = model.worked_out(draft);
        let draft = &*draft;
        // The reason an expression gives no number, not that its text is none.
        let explained = |error: String| {
            unreadable
                .iter()
                .find(|held| error.contains(held.text.trim()))
                .map_or(error, |held| format!("{}: {}", held.field, held.reason))
        };
        let spec = rspice_simulation::analysis_preparation::analysis_draft_spec(state, draft)
            .map_err(explained)?;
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
