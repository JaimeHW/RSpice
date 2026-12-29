//! A strip of a results sheet as the sheet draws it, for a page to show the same.
//!
//! A sheet of curves draws more than the signals one analysis retains: the reader's expressions,
//! the same signals of other runs, every member of a family on its one strip, each pane on its
//! own scale. What it draws is taken from it here, curve by curve, with the ink, the name and the
//! axis each has. The samples are the run's own, named and not read: whoever draws the page reads
//! what its columns need of them.

use serde::{Deserialize, Serialize};

use crate::display_preferences::CursorInterpolation;
use crate::harmonic_spectrum::lines::CoefficientLine;
use crate::result_presentation::MarkerKind;
use crate::waveform::WaveformValues;

/// One strip: panes stacked under one abscissa, below its digital lanes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrawnStrip {
    /// The analysis it is of, by its number in the run: the first member of a family.
    pub analysis_id: u64,
    /// What the sheet calls it: its analysis, or the family it draws.
    pub title: String,
    pub abscissa: DrawnAbscissa,
    pub lanes: Vec<DrawnLane>,
    pub panes: Vec<DrawnPane>,
    /// How a curve is read between two of its samples.
    pub interpolation: CursorInterpolation,
    /// Cursors A and B, where they stand on this strip.
    pub cursors: [Option<f64>; 2],
    pub markers: Vec<DrawnMarker>,
    pub notes: Vec<DrawnNote>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrawnMarker {
    /// Its tag: its number, and what the reader wrote.
    pub label: String,
    pub kind: MarkerKind,
    /// Where it stands on the abscissa, a search marker where it found its feature.
    pub x: f64,
    /// The curve it rides, by its identity; `None` for a limit, which stands across the strip.
    pub curve: Option<String>,
}

/// A note pinned to the plot rather than to a curve.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrawnNote {
    pub id: u64,
    pub text: String,
    pub anchor: DrawnNoteAnchor,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum DrawnNoteAnchor {
    /// A place in the plot that `axis` rules: shares of its width and height from its top left.
    Place {
        axis: String,
        x_fraction: f64,
        y_fraction: f64,
    },
    /// A point of the data, its value read on `axis`.
    Point { axis: String, x: f64, y: f64 },
}

/// The axis every pane of a strip shares.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrawnAbscissa {
    pub quantity: String,
    pub unit: String,
    pub logarithmic: bool,
    /// The span shown, in source units.
    pub window: (f64, f64),
}

/// One pane, with the axes its curves read against: its own first, then those at its right.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrawnPane {
    pub axes: Vec<DrawnAxis>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrawnAxis {
    /// What tells it from every other axis of the strip, which a note on it names.
    pub key: String,
    /// Empty for a plain number.
    pub unit: String,
    pub logarithmic: bool,
    /// The range the reader set, in source units. Without one the axis fits what the window
    /// shows.
    pub range: Option<(f64, f64)>,
    pub curves: Vec<DrawnCurve>,
}

/// How a curve's samples are joined.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DrawnJoin {
    #[default]
    Line,
    /// Each value held to the next sample.
    Steps,
    Points,
    /// A stem from zero to each value.
    Stems,
    /// A stem from the foot of the axis to each value, as a level in decibels has none from zero.
    StemsFromFoot,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrawnCurve {
    /// What tells it from every other curve of the strip.
    pub identity: String,
    /// How the sheet's legend names it.
    pub label: String,
    /// The family its members are named as one by, `V(out) \u{b7} 100 trials`, where nothing on
    /// the sheet tells them apart.
    pub family: Option<String>,
    /// Its colour on a light ground.
    pub ink: [u8; 3],
    /// Dash and gap, in points; `None` is a solid line.
    pub dash: Option<(f32, f32)>,
    pub join: DrawnJoin,
    #[serde(with = "samples")]
    pub x: WaveformValues,
    #[serde(with = "samples")]
    pub y: WaveformValues,
    /// The spectral lines a waveform is the sum of, for a curve handed over without samples:
    /// adding them up can take longer than a frame, so whoever draws the page does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sum_of: Vec<CoefficientLine>,
}

/// A digital net or bus over the window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrawnLane {
    pub label: String,
    pub ink: [u8; 3],
    /// What it holds, span after span.
    pub spans: Vec<DrawnSpan>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrawnSpan {
    pub from: f64,
    pub to: f64,
    pub level: DrawnLevel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DrawnLevel {
    Low,
    High,
    /// Neither 0 nor 1 is known.
    Unknown,
    /// Driven by nothing.
    Floating,
    /// A bus's word, as the reader reads it.
    Word(String),
}

impl DrawnStrip {
    /// Every curve of the strip, pane by pane.
    pub fn curves(&self) -> impl Iterator<Item = &DrawnCurve> {
        self.panes
            .iter()
            .flat_map(|pane| &pane.axes)
            .flat_map(|axis| &axis.curves)
    }
}

/// Samples as the bytes of their values: a gap in a curve is a NaN, which a JSON number cannot
/// say.
mod samples {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use serde::de::Error as _;
    use serde::ser::Error as _;
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::waveform::WaveformValues;

    pub fn serialize<S: Serializer>(
        values: &WaveformValues,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let mut bytes = Vec::with_capacity(values.len() * 8);
        for block in values.blocks(..) {
            for value in block.map_err(S::Error::custom)?.iter() {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        serializer.serialize_str(&STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<WaveformValues, D::Error> {
        let text = String::deserialize(deserializer)?;
        let bytes = STANDARD.decode(text).map_err(D::Error::custom)?;
        let (values, rest) = bytes.as_chunks::<8>();
        if !rest.is_empty() {
            return Err(D::Error::custom("samples end inside a value"));
        }
        Ok(values.iter().copied().map(f64::from_le_bytes).collect())
    }
}
