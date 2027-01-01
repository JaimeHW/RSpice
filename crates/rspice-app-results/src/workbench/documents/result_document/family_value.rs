//! One value of a family, opened from another page: the sheet that draws it,
//! on that value, with the point or the trial it was read at marked.

use super::{ResultViewer, ResultsParts, SheetContext, hist, sweep, viewer_is_available};
use crate::workbench::framework::requests::ShowFamilyValue;

/// Draw `value` of the shown analysis's family on the sheet that holds it: a
/// Monte Carlo analysis's on the Histogram, a sweep's or a corner table's on
/// the Sweep sheet. An analysis neither draws stays shown as it is.
pub(crate) fn show_family_value(state: &mut ResultsParts<'_>, value: ShowFamilyValue) {
    let population = state
        .model
        .simulation
        .active_analysis()
        .is_some_and(|analysis| rspice_results::population::is_a_population(analysis));
    let sheet = if population {
        ResultViewer::Hist
    } else {
        ResultViewer::Sweep
    };
    if !viewer_is_available(state.results_reads(), sheet) {
        return;
    }
    // A saved document drawn before is no longer in front: what follows is
    // the run's own view, not that document's pane.
    state.results.session.leave_persistent_document();
    state.results.session.viewer = sheet;
    if population {
        hist::show_value(state, value);
    } else {
        sweep::show_value(&mut SheetContext::of(state), value);
    }
}

#[cfg(test)]
mod tests;
