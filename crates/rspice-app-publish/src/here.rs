//! Sheets read where a later frame does not come.
//!
//! A browser keeps the samples of a run that it opened outside the memory of
//! the page, and the window draws a sheet again when they are here. A page is
//! made in one go, so the samples of a result are brought in before its sheets
//! are read. Those of a run too long for that are read a block at a time
//! ([`crate::results::Progress::read`]).

use rspice_app_state::state::SimulationRun;
#[cfg(target_arch = "wasm32")]
use rspice_app_state::state::run_store::browser;
use rspice_results_ui::sheet_view::{SheetReader, SheetRequest, SheetView};

#[cfg(target_arch = "wasm32")]
pub(crate) async fn bring_in(run: &SimulationRun) {
    browser::bring_in(&run.analyses).await;
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) async fn bring_in(_run: &SimulationRun) {}

pub(crate) fn read(
    reader: &mut dyn SheetReader,
    request: SheetRequest,
) -> Result<SheetView, String> {
    #[cfg(target_arch = "wasm32")]
    return browser::reading_at_once(|| reader.read(request));
    #[cfg(not(target_arch = "wasm32"))]
    reader.read(request)
}
