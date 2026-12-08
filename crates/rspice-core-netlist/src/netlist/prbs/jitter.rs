//! Where jitter moves a [`super::Prbs`] source's edges.
//!
//! Spectre's model: an edge's time is its ideal time plus `rj + pj`. The
//! random part `rj` is normally distributed with zero mean and standard
//! deviation `rjrms`, drawn afresh for every edge from `rjseed`. The periodic
//! part is a function of the ideal edge time `t`; for `pjtype=sine` it is
//! `pjamp * cos(2 pi pjfreq t)`, and several tones add.

use crate::Value;
use std::f64::consts::TAU;

/// The shape of periodic jitter, Spectre's `pjtype`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JitterShape {
    /// `cos(2 pi f t)`, Spectre's stated formula.
    #[default]
    Sine,
    /// The sign of the sine shape's cosine: `+1` for the first and last
    /// quarter of each cycle, `-1` between.
    Square,
    /// A ramp from `-1` at the start of each cycle up to `+1` at its end.
    Sawtooth,
}

impl JitterShape {
    /// The shape a `pjtype` value names, in any letter case.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "sine" => Some(Self::Sine),
            "square" => Some(Self::Square),
            "sawtooth" => Some(Self::Sawtooth),
            _ => None,
        }
    }

    /// The `pjtype` value that names this shape.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Sine => "sine",
            Self::Square => "square",
            Self::Sawtooth => "sawtooth",
        }
    }

    /// The shape `cycles` cycles in, from -1 to 1.
    fn at(self, cycles: Value) -> Value {
        match self {
            Self::Sine => (TAU * cycles).cos(),
            Self::Square => {
                if (TAU * cycles).cos() >= 0.0 {
                    1.0
                } else {
                    -1.0
                }
            }
            Self::Sawtooth => 2.0 * (cycles - cycles.floor()) - 1.0,
        }
    }

    /// The most the shape can fall between two times `cycles` cycles apart.
    fn largest_fall(self, cycles: Value) -> Value {
        match self {
            Self::Sine => (TAU * cycles).min(2.0),
            Self::Square | Self::Sawtooth => 2.0,
        }
    }
}

/// One periodic jitter tone: Spectre's `pjamp` and `pjfreq`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JitterTone {
    /// Peak edge displacement in seconds.
    pub amplitude: Value,
    /// Hz.
    pub frequency: Value,
}

/// A source's jitter. The default is none.
#[derive(Debug, Clone, PartialEq)]
pub struct Jitter {
    /// Standard deviation of the random jitter, in seconds (`rjrms`).
    pub random_rms: Value,
    /// Seed of the random jitter (`rjseed`).
    pub random_seed: u64,
    /// The periodic jitter tones (`pjamp`, `pjfreq`).
    pub tones: Vec<JitterTone>,
    /// The periodic jitter's shape (`pjtype`).
    pub shape: JitterShape,
}

impl Default for Jitter {
    fn default() -> Self {
        Self {
            random_rms: 0.0,
            random_seed: Self::DEFAULT_SEED,
            tones: Vec::new(),
            shape: JitterShape::Sine,
        }
    }
}

impl Jitter {
    /// Spectre's `rjseed` default.
    pub const DEFAULT_SEED: u64 = 1;

    /// Whether this jitter moves no edge.
    #[must_use]
    pub fn is_none(&self) -> bool {
        self.random_rms == 0.0 && self.tones.iter().all(|tone| tone.amplitude == 0.0)
    }

    /// Whether some edges move at random.
    #[must_use]
    pub fn is_random(&self) -> bool {
        self.random_rms != 0.0
    }

    pub(super) fn validate(&self) -> Result<(), String> {
        if !(self.random_rms.is_finite() && self.random_rms >= 0.0) {
            return Err(format!(
                "has random jitter RJRMS={}, which must be zero or a positive time",
                self.random_rms
            ));
        }
        for tone in &self.tones {
            if !tone.amplitude.is_finite() {
                return Err(format!(
                    "has periodic jitter PJAMP={}, which must be a finite time",
                    tone.amplitude
                ));
            }
            if tone.amplitude != 0.0 && !(tone.frequency.is_finite() && tone.frequency > 0.0) {
                return Err(format!(
                    "has periodic jitter PJFREQ={}, which must be a positive frequency",
                    tone.frequency
                ));
            }
        }
        Ok(())
    }

    /// The periodic jitter at ideal edge time `time`.
    pub(super) fn periodic_at(&self, time: Value) -> Value {
        self.tones
            .iter()
            .map(|tone| tone.amplitude * self.shape.at(tone.frequency * time))
            .sum()
    }

    /// The most the periodic jitter can fall from one edge to the next,
    /// `bit_period` apart.
    pub(super) fn periodic_fall_per_bit(&self, bit_period: Value) -> Value {
        self.tones
            .iter()
            .map(|tone| tone.amplitude.abs() * self.shape.largest_fall(tone.frequency * bit_period))
            .sum()
    }

    /// The largest periodic displacement of any edge.
    pub(super) fn periodic_peak(&self) -> Value {
        self.tones.iter().map(|tone| tone.amplitude.abs()).sum()
    }

    /// The random displacement of edge `index`, held within `limit`.
    pub(super) fn random_at(&self, index: u64, limit: Value) -> Value {
        if self.random_rms == 0.0 {
            return 0.0;
        }
        (self.random_rms * standard_normal(self.random_seed, index)).clamp(-limit, limit)
    }

    /// The periods of the periodic jitter tones.
    pub(super) fn tone_periods(&self) -> impl Iterator<Item = Value> + '_ {
        self.tones
            .iter()
            .filter(|tone| tone.amplitude != 0.0)
            .map(|tone| 1.0 / tone.frequency)
    }
}

/// A standard normal draw for edge `index` of the stream `seed` names: the
/// same for the same pair on every call, independent between edges, so any
/// edge is found without drawing the ones before it.
pub(super) fn standard_normal(seed: u64, index: u64) -> Value {
    let first = mix(mix(seed) ^ index.wrapping_mul(0xD1B5_4A32_D192_ED03));
    let second = mix(first);
    let unit = 1.0 / (1u64 << 53) as Value;
    // (0, 1] for the logarithm, [0, 1) for the angle.
    let radius = ((first >> 11) + 1) as Value * unit;
    let angle = (second >> 11) as Value * unit;
    (-2.0 * radius.ln()).sqrt() * (TAU * angle).cos()
}

/// SplitMix64's output function.
fn mix(value: u64) -> u64 {
    let mut z = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}
