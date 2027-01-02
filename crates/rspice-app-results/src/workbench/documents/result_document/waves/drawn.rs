//! The strips a sheet of curves draws, handed to a page that shows the same.

use rspice_results::drawn_strip::DrawnStrip;
use rspice_results_ui::derived::Classification;
use rspice_results_ui::waves::drawn::{
    DrawnWith, drawn_against_a_signal, drawn_strip, sheet_strips, still_pairing,
};
use rspice_ui_kit::tokens::Tokens;
use rspice_ui_kit::{EngineeringCanvasTheme, Mode, Theme};

use super::*;
use crate::state::bus_notations;
use crate::workbench::documents::result_document::{
    ResultViewer, ResultsReads, harmonic_balance, sweep,
};

/// The inks of a page: those of a light canvas.
pub(crate) fn paper() -> Tokens {
    Theme {
        mode: Mode::Light,
        canvas_theme: EngineeringCanvasTheme::Light,
        ..Theme::default()
    }
    .tokens()
}

/// The strips of the sheet shown, top to bottom, in the inks a light ground takes. The samples
/// are named and none is read. An analysis that failed is left off, as it is not offered.
///
/// The sheet's models are built again over a copy of its state, since the inks of a curve and of
/// its family follow the canvas they are drawn on.
pub(crate) fn drawn_strips(state: ResultsReads<'_>) -> Result<Vec<DrawnStrip>, String> {
    // An analysis still being checked has no curves yet, and a page is taken once.
    let _waited = state.results.verdicts_waited_for();
    let simulation = &state.model.simulation;
    let Some(run) = simulation.active_run() else {
        return Ok(Vec::new());
    };
    match state.results.session.viewer {
        ResultViewer::Sweep => return Ok(sweep::drawn_strip(state).into_iter().collect()),
        ResultViewer::HarmonicBalance => return harmonic_balance::drawn_strips(state),
        _ => {}
    }
    let policy = state.presentation_policy();
    let paper = paper();
    let mut results = state.results.clone();
    results.models.invalidate();
    let complex_display = policy.complex_number_display();
    let mut models = cached_models(simulation, &mut results, complex_display, &paper);
    // The shape of a long axis arrives a frame later on the sheet. A page is
    // taken once, and may be of a pane no frame has drawn.
    let unshaped = results.models.unshaped();
    if !unshaped.is_empty() {
        unshaped.iter().for_each(Classification::wait);
        results.models.invalidate();
        models = cached_models(simulation, &mut results, complex_display, &paper);
    }
    let notations = bus_notations(&state.model.workspace, &state.model.schematic);
    let run_name = |id: u64| {
        let named = simulation.retained.runs.iter().find(|run| run.id == id);
        named.map_or_else(|| format!("Run {id}"), |run| run.label.clone())
    };
    let mut strips = Vec::new();
    for (place, against) in sheet_strips(&models, &results.session) {
        let model = &models[place];
        let Some(analysis) = run
            .analyses
            .get(model.analysis_index)
            .filter(|analysis| analysis.success)
        else {
            continue;
        };
        if model.reading {
            return Err(format!("{} is still being read", analysis.label));
        }
        let expressions = super::expressions::drawn_strip_exprs(&mut results, model, &paper)?;
        let family = model.family.clone();
        let with = DrawnWith {
            analysis_id: analysis.id,
            expressions,
            interpolation: policy.cursor_interpolation(),
            display_name: &|name| notations.display(name),
            run_name: &run_name,
            members: family.as_ref().map_or("", |family| family.plural()),
        };
        let session = &mut results.session;
        strips.extend(match against {
            None => drawn_strip(model, &models, session, with),
            Some(index) => {
                if let Some(against) = still_pairing(session, index) {
                    return Err(format!(
                        "the plot against {against} is still being calculated"
                    ));
                }
                drawn_against_a_signal(model, session, index, with)
            }
        });
    }
    Ok(strips)
}
