//! What the last run of the deck in front read for each of its
//! measurements, beside them in the outline.

use std::collections::HashMap;
use std::sync::Arc;

use rspice_results::point_readings::Measured;

use super::{Model, NetlistDocumentState, NetlistRoot, RunsState};
use crate::workbench::documents::netlist_document::working_deck_source_in;
use crate::workbench::{MessageCatalog, MessageId};

/// What a deck's last run measured.
pub(super) struct LastMeasured {
    run: u64,
    /// By name in lower case, as a deck's names are read in any case.
    values: Arc<HashMap<String, Measured>>,
    /// Whether the deck was edited since.
    edited: bool,
}

/// What a measurement's row says.
pub(super) struct MeasuredRow {
    /// The value, in the column after the name.
    pub(super) meta: String,
    pub(super) hover: String,
    /// Whether the last run failed to measure it and the deck still reads as
    /// it did then.
    pub(super) failed: bool,
}

/// What the last run of the deck in front measured; `None` for a deck that
/// has not run and for every other netlist.
pub(super) fn by_last_run(
    ctx: &egui::Context,
    model: &Model,
    netlist: &NetlistDocumentState,
    runs: &RunsState,
) -> Option<LastMeasured> {
    if netlist.front.root_kind() != NetlistRoot::Deck {
        return None;
    }
    let last = runs.manual_run.last_of(netlist.front_deck_id()?)?;
    let edited = !netlist
        .run_baseline_shown
        .same(working_deck_source_in(model, netlist), &last.text);
    Some(LastMeasured {
        run: last.run,
        values: kept_values(ctx, model, last.run)?,
        edited,
    })
}

/// What the run of sequence `run` measured, read again only once a run's
/// results change: a sweep can hold thousands of points.
fn kept_values(
    ctx: &egui::Context,
    model: &Model,
    run: u64,
) -> Option<Arc<HashMap<String, Measured>>> {
    type Kept = ((u64, u64), Arc<HashMap<String, Measured>>);
    let key = (run, model.simulation.view.data_version);
    let id = egui::Id::new("workbench.netlist.navigator.measured");
    if let Some((of, values)) = ctx.data(|data| data.get_temp::<Kept>(id))
        && of == key
    {
        return Some(values);
    }
    let run = model.simulation.retained.run_by_sequence(run)?;
    let values = Arc::new(
        rspice_results::point_readings::measured(run)
            .into_iter()
            .map(|measured| (measured.name.to_lowercase(), measured))
            .collect::<HashMap<_, _>>(),
    );
    ctx.data_mut(|data| data.insert_temp::<Kept>(id, (key, Arc::clone(&values))));
    Some(values)
}

impl LastMeasured {
    /// What the row of the measurement `name` says; `None` for one the last
    /// run did not hold.
    pub(super) fn row(&self, name: &str, messages: MessageCatalog) -> Option<MeasuredRow> {
        let measured = self.values.get(&name.to_lowercase())?;
        let meta = match (measured.value(), self.edited) {
            (Some(value), false) => value,
            (Some(value), true) => messages.format(
                MessageId::NetlistNavigatorMeasuredBefore,
                &[("value", &value)],
            ),
            (None, false) => messages
                .text(MessageId::NetlistNavigatorMeasureFailed)
                .into(),
            (None, true) => messages
                .text(MessageId::NetlistNavigatorMeasureHadFailed)
                .into(),
        };
        let mut hover = messages.format(
            MessageId::NetlistNavigatorMeasuredByRun,
            &[
                ("run", &self.run.to_string()),
                ("name", &measured.name),
                ("outcome", &measured.outcome()),
            ],
        );
        if self.edited {
            hover.push(' ');
            hover.push_str(&messages.text(MessageId::NetlistNavigatorMeasuredEdited));
        }
        Some(MeasuredRow {
            meta,
            hover,
            failed: measured.failed > 0 && !self.edited,
        })
    }
}
