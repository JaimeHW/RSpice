//! The waveforms the sheet rebuilds from its spectra, each made once and away
//! from the frame when it takes long.
//!
//! A waveform is kept under its trace's own key, over the whole of its span
//! and, while the reader looks at a shorter stretch than its outline can
//! show, over that stretch and as much again around it, so most of a pan is
//! drawn from what is held.

use super::HarmonicTrace;
use egui::Ui;
use rspice_results::harmonic_spectrum::lines::CoefficientLine;
use rspice_results::harmonic_spectrum::waveform::{
    WaveformOutline, WaveformSampling, waveform_span,
};
use rspice_results::result_presentation::ResultPart;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// How many periods of its lowest line the rebuilt waveform spans.
const PERIODS: f64 = 2.0;

/// The columns a waveform is outlined in, with two values to each: enough
/// that the part of it in view, at least a quarter, has one to a pixel.
const COLUMNS: usize = 1 << 13;

/// How much of an outline has to be in view for it to be drawn: less than a
/// quarter of it and its columns are wider than the plot's pixels.
const LEAST_SHARE: f64 = 0.25;

/// How many turns of a line the frame works out itself: about a hundredth of
/// a second of them unoptimized. The page has one thread, and works them all
/// out.
const FRAME_TURNS: usize = if cfg!(target_arch = "wasm32") {
    usize::MAX
} else {
    1 << 19
};

/// One stretch of a waveform, once it has been worked out.
type Arriving = Arc<OnceLock<Arc<WaveformOutline>>>;

/// A stretch that has been asked for.
#[derive(Clone)]
struct Stretch {
    window: (f64, f64),
    outline: Arriving,
}

impl Stretch {
    /// Work out `trace` over `window`, on this frame when it is short.
    fn of(ui: &Ui, trace: &HarmonicTrace, window: (f64, f64)) -> Self {
        let outline = Arriving::default();
        let made = Self {
            window,
            outline: Arc::clone(&outline),
        };
        let Some(sampling) = WaveformSampling::of(&trace.lines, window, COLUMNS) else {
            return made;
        };
        let work = move |lines: &[CoefficientLine], outline: &Arriving| {
            // Nobody else holds what nobody waits for.
            let wanted = || Arc::strong_count(outline) > 1;
            if let Some(read) = sampling.read(lines, &wanted) {
                let _ = outline.set(Arc::new(read));
            }
        };
        if sampling.samples().saturating_mul(trace.lines.len()) > FRAME_TURNS {
            let (lines, ctx) = (Arc::clone(&trace.lines), ui.ctx().clone());
            let arriving = Arc::clone(&outline);
            let spawned = std::thread::Builder::new()
                .name("rebuilt waveform".to_owned())
                .spawn(move || {
                    work(&lines, &arriving);
                    ctx.request_repaint();
                });
            if spawned.is_ok() {
                return made;
            }
        }
        work(&trace.lines, &outline);
        made
    }

    fn arrived(&self) -> Option<&Arc<WaveformOutline>> {
        self.outline.get()
    }

    /// Whether its outline shows `view` as finely as a plot can.
    fn shows(&self, view: (f64, f64)) -> bool {
        self.window.0 <= view.0
            && view.1 <= self.window.1
            && (view.1 - view.0 >= LEAST_SHARE * (self.window.1 - self.window.0)
                || self.arrived().is_some_and(|outline| outline.whole))
    }
}

/// What is held of one trace's waveform.
struct Held {
    whole: Stretch,
    /// The stretch in view, when the whole does not show it finely enough.
    near: Option<Stretch>,
    /// The stretch being worked out to take its place.
    next: Option<Stretch>,
    /// The pass it was last drawn in.
    drawn: u64,
}

/// The waveforms held for one sheet.
#[derive(Clone, Default)]
struct Rebuilt(Arc<Mutex<HashMap<ResultPart, Held>>>);

/// A trace's waveform as a frame draws it.
pub(super) struct Waveform {
    pub outline: Arc<WaveformOutline>,
    /// The curve's identity: the trace's, over the stretch the outline is of.
    pub key: ResultPart,
    /// The least and greatest value of the whole waveform.
    pub extent: Option<(f64, f64)>,
}

/// How long the waveform of `trace` is.
pub(super) fn span(trace: &HarmonicTrace) -> Option<f64> {
    waveform_span(&trace.lines, PERIODS)
}

/// The whole waveform of `trace`, worked out before it returns, for a reader
/// that has no next frame to take it in.
pub(super) fn whole(trace: &HarmonicTrace) -> Option<Waveform> {
    let window = (0.0, span(trace)?);
    let sampling = WaveformSampling::of(&trace.lines, window, COLUMNS)?;
    let outline = Arc::new(sampling.read(&trace.lines, &|| true)?);
    Some(Waveform {
        extent: outline.extent,
        outline,
        key: trace.cache_key.part(("waveform", &trace.name)),
    })
}

/// The waveform of `trace` for a plot showing `view` of it, or the whole of
/// it. `None` while it is being worked out; the window is drawn again when it
/// arrives.
pub(super) fn waveform(
    ui: &Ui,
    trace: &HarmonicTrace,
    view: Option<(f64, f64)>,
) -> Option<Waveform> {
    let span = span(trace)?;
    let pass = ui.ctx().cumulative_pass_nr();
    let held = ui.data_mut(|data| {
        data.get_temp_mut_or_default::<Rebuilt>(ui.id().with("rspice.results.rebuilt-waveforms"))
            .clone()
    });
    let mut held = held.0.lock().unwrap_or_else(PoisonError::into_inner);
    // A trace no longer drawn, or one of a result no longer shown.
    held.retain(|_, held| held.drawn + 2 >= pass);
    let key = trace.cache_key.part(("waveform", &trace.name));
    let entry = held.entry(key).or_insert_with(|| Held {
        whole: Stretch::of(ui, trace, (0.0, span)),
        near: None,
        next: None,
        drawn: pass,
    });
    entry.drawn = pass;
    let whole = Arc::clone(entry.whole.arrived()?);
    let view = view.map_or((0.0, span), |(from, to)| (from.max(0.0), to.min(span)));
    let shown = if view.0 >= view.1 || entry.whole.shows(view) {
        entry.near = None;
        entry.next = None;
        &entry.whole
    } else {
        if entry
            .next
            .as_ref()
            .is_some_and(|next| next.arrived().is_some())
        {
            entry.near = entry.next.take();
        }
        let near = entry.near.as_ref().is_some_and(|near| near.shows(view));
        if near {
            entry.next = None;
        } else if !entry.next.as_ref().is_some_and(|next| next.shows(view)) {
            let margin = (view.1 - view.0) / 2.0;
            let window = ((view.0 - margin).max(0.0), (view.1 + margin).min(span));
            let next = Stretch::of(ui, trace, window);
            if next.arrived().is_some() {
                entry.near = Some(next);
                entry.next = None;
            } else {
                entry.next = Some(next);
            }
        }
        // Until the stretch in view arrives, the one before it is drawn if it
        // covers the view, and the whole's outline if not.
        entry
            .near
            .as_ref()
            .filter(|near| near.window.0 <= view.0 && view.1 <= near.window.1)
            .unwrap_or(&entry.whole)
    };
    Some(Waveform {
        outline: Arc::clone(shown.arrived()?),
        key: key.part((shown.window.0.to_bits(), shown.window.1.to_bits())),
        extent: whole.extent,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_results::waveform::HeldColumn;
    use rspice_ui_kit::raster::HeadlessContext as _;

    /// Two tones `beat` apart at 1 GHz with their third-order products.
    fn close_tones(beat: f64) -> HarmonicTrace {
        let line = |frequency: f64, re: f64| CoefficientLine {
            frequency,
            re,
            im: 0.0,
        };
        HarmonicTrace {
            name: "V(out)".to_owned(),
            frequency: HeldColumn::from(Vec::new()),
            magnitude: HeldColumn::from(Vec::new()),
            lines: [
                line(beat, 0.01),
                line(1.0e9 - beat, 0.1),
                line(1.0e9, 1.0),
                line(1.0e9 + beat, 1.0),
                line(1.0e9 + 2.0 * beat, 0.1),
                line(5.0e9 + 2.0 * beat, 0.01),
            ]
            .into(),
            color: egui::Color32::WHITE,
            cache_key: ResultPart::fixture(1),
        }
    }

    /// The waveform of two close tones is worked out away from the frame,
    /// once: the frames after it arrived draw the one outline, at two values
    /// to a column however many samples the beat holds, and a pan inside the
    /// stretch held asks for no other.
    #[test]
    fn two_close_tones_are_rebuilt_once_and_away_from_the_frame() {
        let trace = close_tones(1.0e3);
        let ctx = egui::Context::default();
        let frame = |view: Option<(f64, f64)>| {
            let mut shown = None;
            let _ = ctx.run_headless(egui::RawInput::default(), |ui| {
                shown = Some(waveform(ui, &trace, view));
            });
            shown.expect("the frame ran")
        };
        let arrived = |view: Option<(f64, f64)>, before: Option<ResultPart>| {
            let start = std::time::Instant::now();
            loop {
                if let Some(shown) = frame(view)
                    && Some(shown.key) != before
                {
                    return shown;
                }
                assert!(
                    start.elapsed() < std::time::Duration::from_secs(60),
                    "the waveform never arrived"
                );
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        };
        assert!(
            frame(None).is_none(),
            "the first frame does not wait for it"
        );
        let whole = arrived(None, None);
        assert!(whole.outline.time.len() <= 2 * COLUMNS);
        let (low, high) = whole.extent.expect("finite values");
        assert!(
            high > 2.1 && low < -2.1,
            "the tones add at the beat: {low}..{high}"
        );
        for _ in 0..3 {
            let again = frame(None).expect("held");
            assert!(Arc::ptr_eq(&again.outline, &whole.outline));
        }

        // A few periods of the carrier are drawn sample by sample.
        let near = arrived(Some((1.0e-3, 1.0e-3 + 1.0e-8)), Some(whole.key));
        assert!(near.outline.whole);
        assert_eq!(near.extent, whole.extent);
        let panned = frame(Some((1.0e-3 + 3.0e-9, 1.0e-3 + 1.3e-8))).expect("held");
        assert!(Arc::ptr_eq(&panned.outline, &near.outline));
        // Back at the whole, its outline is still there.
        let back = frame(None).expect("held");
        assert!(Arc::ptr_eq(&back.outline, &whole.outline));
    }
}
