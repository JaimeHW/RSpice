//! One realisation of a noise or random source, drawn as the run draws it.
//!
//! `TRNOISE` and `TRRANDOM` are not functions of time a spec can be asked
//! for: a transient expands each into a sample train before it builds the
//! circuit, seeded by the test's noise seed (`NOISESEED=`, else the engine's
//! own default) and the source's name. The preview asks that same expander
//! for the train ([`rspice_core::engine::expand_transient_noise`]), so the
//! curve it draws is the draw a run of the test makes for that source, not a
//! second generator's idea of one.
//!
//! The train is drawn up to the end of the window being looked at rather than
//! to the run's stop: the expander's trains keep the same values over any
//! shorter horizon, so the part drawn is the run's own, and a preview of the
//! first microsecond of a one-second run does not generate the whole second.
//! A long train is drawn off the thread that asks for it, which shows that it
//! is being drawn until it is ready.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rspice_core::netlist::{Element, ElementKind, ElementProvenance, SourceSpec};

use super::{PreviewTiming, transient_part};

/// What a drawn noise or random curve is one of.
#[derive(Debug, Clone, PartialEq)]
pub struct Realisation {
    /// The run seed the train was drawn from: the test's noise seed, or
    /// `None` for the engine's own default.
    pub seed: Option<u64>,
    /// The source name the train was drawn for, which the engine folds into
    /// the seed so that every source draws its own train.
    pub drawn_for: String,
    /// Three standard deviations either side of the level the white noise
    /// is drawn about, where the source draws white noise.
    pub band: Option<(f64, f64)>,
}

impl Realisation {
    /// What a noise or random spec draws, for the source `name` under
    /// `timing`; `None` for a spec that draws nothing.
    #[must_use]
    pub fn of(spec: &SourceSpec, name: &str, timing: PreviewTiming) -> Option<Self> {
        let level = dc_level(spec);
        let band = match transient_part(spec) {
            SourceSpec::TrNoise { na, .. } if na.is_finite() && *na > 0.0 => {
                Some((level - 3.0 * na, level + 3.0 * na))
            }
            SourceSpec::TrNoise { .. } | SourceSpec::TrRandom { .. } => None,
            _ => return None,
        };
        Some(Self {
            seed: timing.noise_seed,
            drawn_for: name.to_owned(),
            band,
        })
    }
}

/// The DC level a noise train is drawn about: the card's own `DC`, which the
/// engine adds to every sample.
fn dc_level(spec: &SourceSpec) -> f64 {
    match spec {
        SourceSpec::Distortion { inner, .. } | SourceSpec::RfPort { inner, .. } => dc_level(inner),
        SourceSpec::DcTransient { dc_value, .. } | SourceSpec::DcAcTransient { dc_value, .. } => {
            *dc_value
        }
        _ => 0.0,
    }
}

/// Whether `spec` draws a noise or random train.
#[must_use]
pub fn draws_a_train(spec: &SourceSpec) -> bool {
    matches!(
        transient_part(spec),
        SourceSpec::TrNoise { .. } | SourceSpec::TrRandom { .. }
    )
}

/// What [`drawn`] hands back: the spec itself, or the train the run plays in
/// its place, shared with every other surface drawing the same train.
pub(super) enum Drawn<'a> {
    /// The spec draws no train, and is drawn as it stands.
    Itself(&'a SourceSpec),
    /// The spec with its train drawn.
    Train(Arc<SourceSpec>),
}

impl std::ops::Deref for Drawn<'_> {
    type Target = SourceSpec;

    fn deref(&self) -> &SourceSpec {
        match self {
            Self::Itself(spec) => spec,
            Self::Train(train) => train,
        }
    }
}

/// What stands where a curve will be while its train is being drawn.
pub const BEING_DRAWN: &str = "Computing one random draw\u{2026}";

/// Whether `message` says a train is being drawn, rather than why there is
/// no curve: a surface showing it asks to be drawn again shortly.
#[must_use]
pub fn is_being_drawn(message: &str) -> bool {
    message == BEING_DRAWN
}

/// `spec` with its noise or random train drawn for the source `name`, up to
/// `horizon` seconds: the sample train the engine plays in its place. A spec
/// that draws no train is handed back as it came.
///
/// A train already drawn as far as `horizon`, or further, is the one handed
/// back: the expander's trains keep their values over any shorter horizon,
/// so panning or zooming inside what is drawn draws nothing again. A train
/// that has to be drawn further is drawn to twice as far as before, so a
/// reader panning on through a run draws it a few times, not every frame.
/// A long train is drawn off the caller's thread, and until it is ready the
/// answer is [`BEING_DRAWN`]; a train nobody asks for any more is abandoned.
///
/// The engine's own refusal (a sample count no machine can hold, a train it
/// cannot allocate) is handed back in its own words.
pub(super) fn drawn<'a>(
    spec: &'a SourceSpec,
    name: &str,
    timing: PreviewTiming,
    horizon: f64,
) -> Result<Drawn<'a>, String> {
    if !draws_a_train(spec) {
        return Ok(Drawn::Itself(spec));
    }
    let horizon = if horizon.is_finite() && horizon > 0.0 {
        horizon.min(timing.tstop)
    } else {
        timing.tstop
    };
    let key = DrawKey {
        spec: format!("{spec:?}"),
        name: name.to_ascii_uppercase(),
        seed: timing.noise_seed,
    };
    let mut trains = drawn_trains()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(held) = trains
        .held
        .iter()
        .find(|held| held.key == key && held.horizon >= horizon)
    {
        return held.train.clone().map(Drawn::Train);
    }
    if let Some(job) = trains
        .jobs
        .iter()
        .find(|job| job.key == key && job.horizon >= horizon)
    {
        job.interest.ask();
        return Err(BEING_DRAWN.to_owned());
    }
    let drawn_before = trains
        .held
        .iter()
        .filter(|held| held.key == key)
        .map(|held| held.horizon)
        .fold(0.0, f64::max);
    let horizon = horizon.max(2.0 * drawn_before).min(timing.tstop);
    if cfg!(target_arch = "wasm32") || samples_to(spec, horizon, timing) <= DRAWN_HERE {
        drop(trains);
        let train = draw(
            spec,
            name,
            timing.noise_seed,
            horizon,
            &rspice_core::NoAbort,
        );
        let mut trains = drawn_trains()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        return trains.hold(key, horizon, train).map(Drawn::Train);
    }
    let interest = Interest::new();
    trains.jobs.push(Job {
        key: key.clone(),
        horizon,
        interest: interest.clone(),
    });
    drop(trains);
    let (spec, name, seed, held_key) = (
        spec.clone(),
        name.to_owned(),
        timing.noise_seed,
        key.clone(),
    );
    let spawned = std::thread::Builder::new()
        .name("stimulus noise train".to_owned())
        .spawn(move || {
            let train = draw(&spec, &name, seed, horizon, &interest);
            let mut trains = drawn_trains()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            trains
                .jobs
                .retain(|job| !Arc::ptr_eq(&job.interest.asked, &interest.asked));
            // A train abandoned half drawn is no train at all.
            if !rspice_core::AbortSignal::is_aborted(&interest) {
                drop(trains.hold(held_key, horizon, train));
            }
        });
    if let Err(error) = spawned {
        let mut trains = drawn_trains()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        trains.jobs.retain(|job| job.key != key);
        return Err(format!(
            "The preview could not start drawing this train: {error}"
        ));
    }
    Err(BEING_DRAWN.to_owned())
}

/// The train itself, from the engine's own expander.
fn draw(
    spec: &SourceSpec,
    name: &str,
    seed: Option<u64>,
    horizon: f64,
    abort: &dyn rspice_core::AbortSignal,
) -> Result<SourceSpec, String> {
    let mut elements = [Element {
        name: name.to_owned(),
        kind: ElementKind::VoltageSource(spec.clone()),
        nodes: vec!["p".to_owned(), "n".to_owned()],
        provenance: ElementProvenance::default(),
    }];
    rspice_core::engine::expand_transient_noise(&mut elements, seed, horizon, abort)
        .map_err(|error| error.to_string())
        .map(|()| {
            let [element] = elements;
            match element.kind {
                ElementKind::VoltageSource(spec) | ElementKind::CurrentSource(spec) => spec,
                _ => unreachable!("the element was built as a voltage source"),
            }
        })
}

/// About how many samples the train of `spec` holds up to `horizon`.
fn samples_to(spec: &SourceSpec, horizon: f64, timing: PreviewTiming) -> f64 {
    let step = |interval: f64| {
        if interval.is_finite() && interval > 0.0 {
            interval
        } else {
            timing.tstep.max(f64::MIN_POSITIVE)
        }
    };
    match transient_part(spec) {
        SourceSpec::TrNoise { nt, .. } => horizon / step(*nt),
        SourceSpec::TrRandom {
            sample_interval,
            delay,
            ..
        } => (horizon - delay).max(0.0) / step(*sample_interval),
        _ => 0.0,
    }
}

/// The longest train drawn on the caller's own thread: one this short is
/// drawn in well under a frame, and drawing it here keeps its first frame
/// whole.
const DRAWN_HERE: f64 = 65_536.0;

/// How many drawn trains are kept between frames.
const HELD_TRAINS: usize = 32;

/// How long a train being drawn goes unasked for before it is abandoned: a
/// surface waiting for one asks again every frame it repaints.
const FORGOTTEN_AFTER: std::time::Duration = std::time::Duration::from_secs(2);

/// What one drawn train was drawn from, whatever horizon it was drawn to.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DrawKey {
    spec: String,
    name: String,
    seed: Option<u64>,
}

/// A train drawn, and how far.
struct HeldTrain {
    key: DrawKey,
    horizon: f64,
    train: Result<Arc<SourceSpec>, String>,
}

/// A train being drawn off the caller's thread.
struct Job {
    key: DrawKey,
    horizon: f64,
    interest: Interest,
}

/// The trains drawn and being drawn.
#[derive(Default)]
struct Trains {
    held: Vec<HeldTrain>,
    jobs: Vec<Job>,
}

impl Trains {
    /// Keep a train drawn to `horizon`, in place of any of the same source
    /// drawn less far, which it holds.
    fn hold(
        &mut self,
        key: DrawKey,
        horizon: f64,
        train: Result<SourceSpec, String>,
    ) -> Result<Arc<SourceSpec>, String> {
        let train = train.map(Arc::new);
        self.held
            .retain(|held| held.key != key || held.horizon > horizon);
        // A handful of trains is the working set: the stimulus being edited,
        // the one being placed, and a library's thumbnails. Older ones are
        // drawn again if they come back.
        if self.held.len() >= HELD_TRAINS {
            drop(self.held.remove(0));
        }
        self.held.push(HeldTrain {
            key,
            horizon,
            train: train.clone(),
        });
        train
    }
}

/// When a train being drawn was last asked for, which abandons it once
/// nobody has asked for a while: the stimulus changed, or the surface
/// showing it closed.
#[derive(Clone)]
struct Interest {
    started: crate::time_compat::Instant,
    /// Milliseconds after `started` it was last asked for.
    asked: Arc<AtomicU64>,
}

impl Interest {
    fn new() -> Self {
        Self {
            started: crate::time_compat::Instant::now(),
            asked: Arc::new(AtomicU64::new(0)),
        }
    }

    fn since_started(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn ask(&self) {
        self.asked.store(self.since_started(), Ordering::Relaxed);
    }
}

impl rspice_core::AbortSignal for Interest {
    fn is_aborted(&self) -> bool {
        let asked = self.asked.load(Ordering::Relaxed);
        let forgotten = u64::try_from(FORGOTTEN_AFTER.as_millis()).unwrap_or(u64::MAX);
        self.since_started().saturating_sub(asked) > forgotten
    }
}

fn drawn_trains() -> &'static Mutex<Trains> {
    static TRAINS: OnceLock<Mutex<Trains>> = OnceLock::new();
    TRAINS.get_or_init(Mutex::default)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timing(tstop: f64) -> PreviewTiming {
        PreviewTiming {
            tstep: tstop / 1000.0,
            tstop,
            from_analysis: true,
            ..PreviewTiming::default()
        }
    }

    fn spec(text: &str) -> SourceSpec {
        rspice_core::netlist::parse_source_spec_text(
            text,
            0,
            &rspice_core::netlist::ParamContext::new(),
        )
        .expect("a card the engine's own parser reads")
    }

    fn train(drawn: Result<Drawn<'_>, String>) -> Arc<SourceSpec> {
        match drawn {
            Ok(Drawn::Train(train)) => train,
            Ok(Drawn::Itself(_)) => panic!("no train was drawn"),
            Err(reason) => panic!("{reason}"),
        }
    }

    /// Panning or zooming inside the part of a run a train is drawn over
    /// draws nothing again: the train drawn is the one handed back, shared,
    /// not copied.
    #[test]
    fn panning_within_a_drawn_train_draws_nothing_new() {
        let noise = spec("TRNOISE(1m 1u 0 0)");
        let timing = timing(1e-3);
        let first = train(drawn(&noise, "VPAN", timing, 400e-6));
        for stop in [100e-6, 250e-6, 400e-6] {
            let again = train(drawn(&noise, "VPAN", timing, stop));
            assert!(
                Arc::ptr_eq(&first, &again),
                "drawn again for a window to {stop}"
            );
        }
    }

    /// A train too long to draw in a frame is drawn off the caller's thread:
    /// until it is ready the preview says it is being drawn, and then it is
    /// the train.
    #[test]
    fn a_long_train_is_drawn_off_the_callers_thread() {
        let noise = spec("TRNOISE(1m 1n 0 0)");
        let timing = timing(1e-3);
        let asked = drawn(&noise, "VLONG", timing, 1e-3);
        assert!(
            matches!(&asked, Err(reason) if is_being_drawn(reason)),
            "a million samples were drawn on the caller's thread"
        );
        let started = std::time::Instant::now();
        let ready = loop {
            match drawn(&noise, "VLONG", timing, 1e-3) {
                Err(reason) if is_being_drawn(&reason) => {
                    assert!(
                        started.elapsed() < std::time::Duration::from_secs(60),
                        "the train was never drawn"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                other => break train(other),
            }
        };
        assert!(Arc::ptr_eq(
            &ready,
            &train(drawn(&noise, "VLONG", timing, 0.5e-3))
        ));
    }
}
