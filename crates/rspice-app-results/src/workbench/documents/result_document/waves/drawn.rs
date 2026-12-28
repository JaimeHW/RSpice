//! The strips a sheet of curves draws, handed to a page that shows the same.

use rspice_results::drawn_strip::DrawnStrip;
use rspice_results_ui::waves::drawn::{DrawnWith, drawn_strip};
use rspice_results_ui::waves::stack::model_is_visible;
use rspice_ui_kit::{EngineeringCanvasTheme, Mode, Theme};

use super::*;
use crate::state::bus_notations;
use crate::workbench::documents::result_document::ResultsReads;

/// The strips of the sheet shown, top to bottom, in the inks a light ground takes. The samples
/// are named and none is read. An analysis that failed is left off, as it is not offered.
///
/// The sheet's models are built again over a copy of its state, since the inks of a curve and of
/// its family follow the canvas they are drawn on.
pub(crate) fn drawn_strips(state: ResultsReads<'_>) -> Result<Vec<DrawnStrip>, String> {
    let simulation = &state.model.simulation;
    let Some(run) = simulation.active_run() else {
        return Ok(Vec::new());
    };
    let policy = state.presentation_policy();
    let paper = Theme {
        mode: Mode::Light,
        canvas_theme: EngineeringCanvasTheme::Light,
        ..Theme::default()
    }
    .tokens();
    let mut results = state.results.clone();
    results.models.invalidate();
    let complex_display = policy.complex_number_display();
    let models = cached_models(simulation, &mut results, complex_display, &paper);
    let notations = bus_notations(&state.model.workspace, &state.model.schematic);
    let run_name = |id: u64| {
        let named = simulation.retained.runs.iter().find(|run| run.id == id);
        named.map_or_else(|| format!("Run {id}"), |run| run.label.clone())
    };
    let mut strips = Vec::new();
    for model in models.iter() {
        let analysis = run.analyses.get(model.analysis_index);
        let Some(analysis) = analysis.filter(|analysis| {
            analysis.success && model_is_visible(model, &models, &results.session)
        }) else {
            continue;
        };
        if model.reading {
            return Err(format!("{} is still being read", analysis.label));
        }
        let expressions = super::expressions::drawn_strip_exprs(&mut results, model, &paper)?;
        let family = rspice_results_ui::waves::family_of(&run.analyses, model.analysis_index);
        strips.extend(drawn_strip(
            model,
            &models,
            &mut results.session,
            DrawnWith {
                analysis_id: analysis.id,
                expressions,
                interpolation: policy.cursor_interpolation(),
                display_name: &|name| notations.display(name),
                run_name: &run_name,
                members: family.as_ref().map_or("", |family| family.plural()),
            },
        ));
    }
    Ok(strips)
}
