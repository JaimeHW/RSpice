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

use std::sync::{Mutex, OnceLock};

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

/// `spec` with its noise or random train drawn for the source `name`, up to
/// `horizon` seconds: the sample train the engine plays in its place. A spec
/// that draws no train is handed back as it came.
///
/// The engine's own refusal (a sample count no machine can hold, a train it
/// cannot allocate) is handed back in its own words.
pub fn drawn(
    spec: &SourceSpec,
    name: &str,
    timing: PreviewTiming,
    horizon: f64,
) -> Result<SourceSpec, String> {
    if !draws_a_train(spec) {
        return Ok(spec.clone());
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
        horizon: horizon.to_bits(),
    };
    let held = drawn_trains()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .find(|(held, _)| *held == key)
        .map(|(_, train)| train.clone());
    if let Some(train) = held {
        return train;
    }
    let mut elements = [Element {
        name: name.to_owned(),
        kind: ElementKind::VoltageSource(spec.clone()),
        nodes: vec!["p".to_owned(), "n".to_owned()],
        provenance: ElementProvenance::default(),
    }];
    let train = rspice_core::engine::expand_transient_noise(
        &mut elements,
        timing.noise_seed,
        horizon,
        &rspice_core::NoAbort,
    )
    .map_err(|error| error.to_string())
    .map(|()| {
        let [element] = elements;
        match element.kind {
            ElementKind::VoltageSource(spec) | ElementKind::CurrentSource(spec) => spec,
            _ => unreachable!("the element was built as a voltage source"),
        }
    });
    let mut trains = drawn_trains()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // A handful of trains is the working set: the stimulus being edited, the
    // one being placed, and a library's thumbnails. Older ones are drawn
    // again if they come back.
    if trains.len() >= HELD_TRAINS {
        drop(trains.remove(0));
    }
    trains.push((key, train.clone()));
    train
}

/// How many drawn trains are kept between frames.
const HELD_TRAINS: usize = 32;

/// What one drawn train was drawn from.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DrawKey {
    spec: String,
    name: String,
    seed: Option<u64>,
    horizon: u64,
}

type HeldTrain = (DrawKey, Result<SourceSpec, String>);

fn drawn_trains() -> &'static Mutex<Vec<HeldTrain>> {
    static TRAINS: OnceLock<Mutex<Vec<HeldTrain>>> = OnceLock::new();
    TRAINS.get_or_init(Mutex::default)
}
