//! Which of a plot's curves is stroked over which. A curve that runs the
//! whole height of the plot within each of its columns, as a fast signal does
//! over a long record, hides whatever is stroked before it. So the tallest
//! curve is stroked first and the flat ones over it, and the signal the
//! reader selected over them all.

use super::pane::family_part;
use super::{StripModel, StripTrace, stable_hash};
use rspice_results::family_projection::FamilyPart;
use rspice_ui_kit::plot::{TraceAxis, XScale};
use std::sync::Arc;

/// How tall each trace of a pane stands, and which of them the reader
/// selected.
#[derive(Debug, Clone, Default)]
pub struct Standing {
    /// The least and the greatest value each trace draws over its whole
    /// record, in the pane's order.
    spans: Arc<[Option<(f64, f64)>]>,
    /// The places among the strip's traces of those selected, in order.
    selected: Arc<[usize]>,
    /// Told from every other answer by this.
    digest: u64,
}

impl Standing {
    pub(super) fn new(
        model: &StripModel,
        indices: &[usize],
        spans: Vec<Option<(f64, f64)>>,
        selected: &[&str],
    ) -> Self {
        let selected: Vec<usize> = if selected.is_empty() {
            Vec::new()
        } else {
            let names = |trace: &StripTrace| {
                !trace.overlay && selected.contains(&trace.source_waveform_name.as_str())
            };
            let mut places: Vec<usize> = indices
                .iter()
                .copied()
                .filter(|index| model.traces.get(*index).is_some_and(names))
                .collect();
            places.sort_unstable();
            places
        };
        let bits: Vec<Option<(u64, u64)>> = spans
            .iter()
            .map(|span| span.map(|(low, high)| (low.to_bits(), high.to_bits())))
            .collect();
        Self {
            digest: stable_hash(&(bits, &selected)),
            spans: spans.into(),
            selected: selected.into(),
        }
    }

    pub(super) const fn digest(&self) -> u64 {
        self.digest
    }

    /// Where `trace`, the pane's `at`th and the strip's `index`th, is stroked
    /// on `axis`: `highlighted` when the pointer is on it.
    pub(super) fn rank(
        &self,
        (at, index, trace): (usize, usize, &StripTrace),
        axis: TraceAxis,
        highlighted: bool,
    ) -> Rank {
        let nominal = family_part(trace) == FamilyPart::Nominal;
        let layer = if trace.overlay {
            Layer::OtherRun
        } else if highlighted {
            Layer::Pointed
        } else {
            match (self.selected.binary_search(&index).is_ok(), nominal) {
                (false, false) => Layer::Plain,
                (false, true) => Layer::Nominal,
                (true, false) => Layer::Selected,
                (true, true) => Layer::SelectedNominal,
            }
        };
        Rank {
            layer,
            share: share(self.spans.get(at).copied().flatten(), axis),
            // Of two as tall, the one the legend names first is the one seen.
            after: usize::MAX / 2 - at,
        }
    }
}

/// The groups a plot's curves are stroked in, one over the other. Another
/// run's curves lie under those of the run shown, and a Monte Carlo study's
/// nominal over its trials.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Layer {
    OtherRun,
    Plain,
    Nominal,
    Selected,
    SelectedNominal,
    Pointed,
}

/// Where a curve is stroked among the plot's others.
#[derive(Debug, Clone, Copy)]
pub(super) struct Rank {
    layer: Layer,
    /// The share of its axis' height the curve runs over.
    share: f64,
    after: usize,
}

impl Rank {
    /// Where the expression that draws from `low` to `high` on `axis`, the
    /// strip's `slot`th, is stroked: among the signals, over one as tall, and
    /// over a nominal where the pane has one.
    pub(super) fn of_expression(
        span: Option<(f64, f64)>,
        axis: TraceAxis,
        slot: usize,
        beside_nominal: bool,
    ) -> Self {
        Self {
            layer: if beside_nominal {
                Layer::Nominal
            } else {
                Layer::Plain
            },
            share: share(span, axis),
            after: (usize::MAX / 2 + 1).saturating_add(slot),
        }
    }
}

/// `curves` in the order they are stroked.
pub(super) fn in_order<T>(mut curves: Vec<(Rank, T)>) -> Vec<T> {
    curves.sort_by(|(a, _), (b, _)| {
        a.layer
            .cmp(&b.layer)
            .then_with(|| b.share.total_cmp(&a.share))
            .then_with(|| a.after.cmp(&b.after))
    });
    curves.into_iter().map(|(_, curve)| curve).collect()
}

/// The share of `axis`' height that values from `low` to `high` run over,
/// none for a curve that draws nothing. A logarithmic axis has no place for a
/// value at or below zero, so such a curve runs from the foot of the axis.
fn share(span: Option<(f64, f64)>, axis: TraceAxis) -> f64 {
    let Some((low, high)) = span else {
        return 0.0;
    };
    let low = if axis.scale == XScale::Linear || low > 0.0 {
        low
    } else {
        axis.min.min(high)
    };
    let at = |value: f64| axis.scale.normalize(value, axis.min, axis.max);
    let share = (at(high) - at(low)).abs();
    if share.is_finite() { share } else { 0.0 }
}
