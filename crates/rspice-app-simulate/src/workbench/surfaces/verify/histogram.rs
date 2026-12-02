//! The distribution of one Monte Carlo output, binned.
//!
//! What is Verify's own: the trials the verification sheet fails, guard band
//! and all, are counted at each bin apart from the rest; the histogram only
//! counts them. The bins are laid so a limit falls on a bin edge, and the
//! axis reaches the samples, the limits and the mean ± 3 standard
//! deviations.
//!
//! Everything is computed from the exact retained samples. A run that kept no
//! samples has no histogram.

use egui::{Color32, Context};

use crate::ui::tokens::Tokens;

/// The count axis's headroom over the tallest bar, as the Results histogram
/// leaves it, so the tags at the top stand clear of the bars.
const HEADROOM: f64 = 1.18;

/// Which side of a limit fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Side {
    /// A floor: a value under it fails.
    Floor,
    /// A ceiling: a value over it fails.
    Ceiling,
}

/// One bound of a limit, drawn over the bars.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Bound {
    pub(super) value: f64,
    pub(super) side: Side,
}

impl Bound {
    /// The bound's tag: `≥ 40 dB` for a floor, `≤ 1.2 mA` for a ceiling.
    pub(super) fn tag(self, unit: &str) -> String {
        let sign = match self.side {
            Side::Floor => '\u{2265}',
            Side::Ceiling => '\u{2264}',
        };
        format!("{sign} {}", super::format_bound(self.value, unit))
    }
}

/// One output's distribution, binned and measured.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct HistogramModel {
    /// Bin edges, one more than there are bins.
    pub(super) edges: Vec<f64>,
    pub(super) counts: Vec<usize>,
    /// Of each bin's samples, how many are failing trials.
    pub(super) failing: Vec<usize>,
    /// The limit's bounds, each inside the axis.
    pub(super) limits: Vec<Bound>,
    pub(super) mean: f64,
    pub(super) std_dev: f64,
    /// The axis: the samples, the limits and mean ± 3 standard deviations,
    /// out to the bin edges.
    pub(super) axis: (f64, f64),
}

impl HistogramModel {
    /// The count axis's top: the tallest bar and its headroom, never under
    /// four, so a count axis is ruled in whole trials.
    pub(super) fn count_top(&self) -> f64 {
        let peak = self.counts.iter().copied().max().unwrap_or(0) as f64;
        (peak * HEADROOM).ceil().max(4.0)
    }

    /// The bin a sample was counted in, by the rule that counted it, so a
    /// bar's trials are exactly those its count holds.
    pub(super) fn counted_in(&self, sample: f64) -> Option<usize> {
        let first = *self.edges.first()?;
        let width = self.edges.get(1)? - first;
        let last = self.counts.len().checked_sub(1)?;
        (sample.is_finite() && width > 0.0)
            .then(|| (((sample - first) / width).floor().max(0.0) as usize).min(last))
    }

    /// The bin `value` falls in.
    pub(super) fn bin_at(&self, value: f64) -> Option<usize> {
        self.edges
            .windows(2)
            .position(|edge| edge[0] <= value && value < edge[1])
            .or_else(|| {
                (self.edges.last() == Some(&value)).then_some(self.counts.len().saturating_sub(1))
            })
    }
}

/// A 1-2-5 step near `raw`.
pub(super) fn nice_step(raw: f64) -> f64 {
    if !(raw.is_finite() && raw > 0.0) {
        return 1.0;
    }
    let magnitude = 10f64.powf(raw.log10().floor());
    let fraction = raw / magnitude;
    let nice = if fraction <= 1.0 {
        1.0
    } else if fraction <= 2.0 {
        2.0
    } else if fraction <= 2.5 {
        2.5
    } else if fraction <= 5.0 {
        5.0
    } else {
        10.0
    };
    nice * magnitude
}

/// The 1-2-2.5-5 step nearest `raw` by ratio, below it or above.
fn nearest_step(raw: f64) -> f64 {
    let up = nice_step(raw);
    if !(raw.is_finite() && raw > 0.0) {
        return up;
    }
    let magnitude = 10f64.powf(raw.log10().floor());
    let down = [5.0, 2.5, 2.0, 1.0]
        .iter()
        .map(|nice| nice * magnitude)
        .find(|down| *down <= raw)
        .unwrap_or(up);
    if (raw / down).ln() < (up / raw).ln() {
        down
    } else {
        up
    }
}

/// Bin `samples`, each a value and whether its trial passed, with `limits`
/// drawn over them: about 1.5·√n bins across the samples' own spread, so
/// forty samples get nine or ten bars and ten thousand get the cap.
///
/// Returns `None` when there is no finite sample to bin.
pub(super) fn histogram_model(samples: &[(f64, bool)], limits: &[Bound]) -> Option<HistogramModel> {
    histogram_model_binned(samples, limits, 1.5)
}

/// [`histogram_model`] with about `per_root`·√n bins across the samples'
/// spread: a small picture takes finer bars than a plot.
///
/// A limit so far from the samples that no axis out to it can be ruled in
/// floating point, one near the largest number there is, is left off the
/// axis; samples that far apart have no histogram.
pub(super) fn histogram_model_binned(
    samples: &[(f64, bool)],
    limits: &[Bound],
    per_root: f64,
) -> Option<HistogramModel> {
    binned(samples, limits, per_root).or_else(|| binned(samples, &[], per_root))
}

/// [`histogram_model_binned`] with every limit on the axis, or `None` when
/// the axis cannot be ruled out to them all.
fn binned(samples: &[(f64, bool)], limits: &[Bound], per_root: f64) -> Option<HistogramModel> {
    let judged = samples
        .iter()
        .copied()
        .filter(|(sample, _)| sample.is_finite())
        .collect::<Vec<_>>();
    let finite = judged.iter().map(|(sample, _)| *sample).collect::<Vec<_>>();
    if finite.is_empty() {
        return None;
    }
    let count = finite.len() as f64;
    let mean = finite.iter().sum::<f64>() / count;
    let std_dev = if finite.len() > 1 {
        (finite
            .iter()
            .map(|sample| (sample - mean).powi(2))
            .sum::<f64>()
            / (count - 1.0))
            .sqrt()
    } else {
        0.0
    };
    let low = finite.iter().copied().fold(f64::INFINITY, f64::min);
    let high = finite.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let limits = limits
        .iter()
        .copied()
        .filter(|limit| limit.value.is_finite())
        .collect::<Vec<_>>();
    let mut axis_low = low.min(mean - 3.0 * std_dev);
    let mut axis_high = high.max(mean + 3.0 * std_dev);
    for limit in &limits {
        axis_low = axis_low.min(limit.value);
        axis_high = axis_high.max(limit.value);
    }
    if axis_high - axis_low <= f64::EPSILON * axis_low.abs().max(1.0) {
        let half = axis_low.abs().max(1.0) * 0.05;
        axis_low -= half;
        axis_high += half;
    }

    // Bin width: the round step nearest the spread over the bins wanted.
    let target_bins = (count.sqrt() * per_root).clamp(8.0, 96.0);
    let spread = (high - low).max((axis_high - axis_low) * 0.25);
    let width = nearest_step(spread / target_bins);
    // A limit sits on a bin edge; without one, zero does.
    let anchor = limits.first().map_or(0.0, |limit| limit.value);
    let first = anchor - ((anchor - axis_low) / width).ceil() * width;
    let bins = ((axis_high - first) / width).ceil().max(1.0);
    if !(first.is_finite() && bins.is_finite() && (first + bins * width).is_finite()) {
        return None;
    }
    let bins = bins as usize;
    let edges = (0..=bins)
        .map(|index| first + index as f64 * width)
        .collect::<Vec<_>>();
    let mut counts = vec![0; bins];
    let mut failing = vec![0; bins];
    for (sample, passing) in &judged {
        let index = (((sample - first) / width).floor().max(0.0) as usize).min(bins - 1);
        counts[index] += 1;
        if !passing {
            failing[index] += 1;
        }
    }

    Some(HistogramModel {
        axis: (edges[0], edges[bins]),
        edges,
        counts,
        failing,
        limits,
        mean,
        std_dev,
    })
}

/// A tick's label: engineering notation with the output's unit, with as many
/// places as the step needs for two neighbours to differ.
pub(super) fn tick_text(value: f64, step: f64, unit: &str) -> String {
    rspice_results::number_format::tick_with_unit(
        &rspice_results::number_format::tick_label_with_step(value, step),
        unit,
    )
}

/// The page's inks in place of the canvas theme's while a plot that sits on
/// the page or a panel draws, and the canvas theme's again once it has: the
/// plot's ground is the one it stands on, so its ticks, grid and frame take
/// the page's tones in either mode.
pub(super) struct PageInks {
    ctx: Context,
    worn: Tokens,
}

impl PageInks {
    /// Wear the page's inks over `ground` until the guard drops.
    pub(super) fn wear(ctx: &Context, ground: Color32) -> Self {
        let worn = (*Tokens::get(ctx)).clone();
        let mut page = worn.clone();
        let c = &mut page.color;
        c.canvas_bg = ground;
        c.canvas_grid = c.border;
        c.canvas_frame = c.border_strong;
        c.canvas_text = c.text;
        c.canvas_text_dim = c.text_dim;
        c.canvas_text_faint = c.text_faint;
        c.canvas_cursor_a = c.accent;
        c.canvas_cursor_b = c.text_dim;
        page.install(ctx);
        Self {
            ctx: ctx.clone(),
            worn,
        }
    }
}

impl Drop for PageInks {
    fn drop(&mut self) {
        std::mem::take(&mut self.worn).install(&self.ctx);
    }
}
