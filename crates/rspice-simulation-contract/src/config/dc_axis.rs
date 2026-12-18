//! Authored DC axis modes shared by forms, workers and study bases.
use rspice_core::netlist::{DcSweepMode, DcSweepSpec};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DcAxisMode {
    #[default]
    Linear,
    List {
        values: Vec<f64>,
    },
    Decade {
        points_per_decade: usize,
    },
    Octave {
        points_per_octave: usize,
    },
}

/// The primary source's axis mode. Each outer source carries its own, on
/// its [`DcOuterSweep`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DcSweepModes {
    #[serde(default)]
    pub primary: DcAxisMode,
}

/// A source a DC sweep steps around the primary one, with its own range and
/// mode.
///
/// A sweep lists its outer sources nearest the primary first, in the order
/// the `.dc` card names them: each sweeps fully at every value of the next,
/// so the last is the outermost and the first varies fastest, as SPICE,
/// Xyce and LTspice order them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DcOuterSweep {
    pub source: String,
    pub start: f64,
    pub stop: f64,
    pub step: f64,
    #[serde(default)]
    pub mode: DcAxisMode,
}

impl DcOuterSweep {
    pub fn spec(&self) -> DcSweepSpec {
        self.mode.spec(self.start, self.stop, self.step)
    }

    pub fn validate(&self) -> Result<(), String> {
        self.mode.validate(self.start, self.stop, self.step)
    }

    pub fn card_axis(&self) -> String {
        self.mode
            .card_axis(&self.source, self.start, self.stop, self.step)
    }

    /// The engine's form of this sweep.
    pub fn second_sweep(&self) -> rspice_core::netlist::DcSecondSweep {
        let spec = self.spec();
        rspice_core::netlist::DcSecondSweep {
            source: self.source.clone(),
            start: spec.start,
            stop: spec.stop,
            step: spec.step,
            mode: spec.mode,
        }
    }

    /// An authored `.dc` card's outer source.
    pub fn from_card(sweep: &rspice_core::netlist::DcSecondSweep) -> Self {
        Self {
            source: sweep.source.clone(),
            start: sweep.start,
            stop: sweep.stop,
            step: sweep.step,
            mode: (&sweep.mode).into(),
        }
    }
}

impl From<&DcSweepMode> for DcAxisMode {
    fn from(mode: &DcSweepMode) -> Self {
        match mode {
            DcSweepMode::Linear => Self::Linear,
            DcSweepMode::List(values) => Self::List {
                values: values.clone(),
            },
            DcSweepMode::Decade { points_per_decade } => Self::Decade {
                points_per_decade: *points_per_decade,
            },
            DcSweepMode::Octave { points_per_octave } => Self::Octave {
                points_per_octave: *points_per_octave,
            },
        }
    }
}

impl DcAxisMode {
    pub fn spec(&self, start: f64, stop: f64, step: f64) -> DcSweepSpec {
        match self {
            Self::Linear => DcSweepSpec::linear(start, stop, step),
            Self::List { values } => DcSweepSpec::list(values.clone()),
            Self::Decade { points_per_decade } => {
                DcSweepSpec::decade(start, stop, *points_per_decade)
            }
            Self::Octave { points_per_octave } => {
                DcSweepSpec::octave(start, stop, *points_per_octave)
            }
        }
    }

    pub fn validate(&self, start: f64, stop: f64, step: f64) -> Result<(), String> {
        match self {
            Self::Linear => {
                if [start, stop, step].iter().any(|x| !x.is_finite()) {
                    return Err("Sweep start, stop, and step must be finite".into());
                }
                if step == 0.0 {
                    return Err("Step size cannot be zero".into());
                }
                if start != stop && (stop - start).signum() != step.signum() {
                    return Err("Step direction must match sweep direction".into());
                }
            }
            Self::List { values } => {
                if values.is_empty() || values.iter().any(|x| !x.is_finite()) {
                    return Err(
                        "A DC list needs at least one finite value; order and repeats are retained"
                            .into(),
                    );
                }
            }
            Self::Decade {
                points_per_decade: count,
            }
            | Self::Octave {
                points_per_octave: count,
            } => {
                if start > stop {
                    return Err("DEC/OCT require ascending endpoints; use LIST for descending logarithmic coordinates".into());
                }
                if *count == 0
                    || !start.is_finite()
                    || !stop.is_finite()
                    || start <= 0.0
                    || stop <= 0.0
                {
                    return Err("Logarithmic DC sweeps need positive finite endpoints and at least one point per interval".into());
                }
            }
        }
        let points = self
            .spec(start, stop, step)
            .points_bounded_with_abort(2_000_000, &rspice_core::abort_signal::NoAbort)
            .map_err(|error| error.to_string())?;
        if points.is_empty() {
            return Err("DC sweep generated no representable points".into());
        }
        Ok(())
    }

    pub fn card_axis(&self, source: &str, start: f64, stop: f64, step: f64) -> String {
        match self {
            Self::Linear => format!("{source} {start} {stop} {step}"),
            Self::List { values } => format!(
                "{source} LIST {}",
                values
                    .iter()
                    .map(f64::to_string)
                    .collect::<Vec<_>>()
                    .join(" ")
            ),
            Self::Decade { points_per_decade } => {
                format!("{source} DEC {points_per_decade} {start} {stop}")
            }
            Self::Octave { points_per_octave } => {
                format!("{source} OCT {points_per_octave} {start} {stop}")
            }
        }
    }
}

impl DcAxisMode {
    pub fn from_draft(mode: usize, values: &str, points: &str) -> Result<Self, String> {
        match mode {
            0 => Ok(Self::Linear),
            1 => {
                let values = values
                    .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
                    .filter(|s| !s.is_empty())
                    .map(|value| {
                        crate::spice_value::parse_spice_value_checked(value)
                            .map_err(|error| format!("DC list: {error}"))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                if values.is_empty() {
                    return Err("DC list cannot be empty".into());
                }
                Ok(Self::List { values })
            }
            2 | 3 => {
                let count = points
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| "DC points per interval must be a positive integer")?;
                if count == 0 {
                    return Err("DC points per interval must be positive".into());
                }
                if mode == 2 {
                    Ok(Self::Decade {
                        points_per_decade: count,
                    })
                } else {
                    Ok(Self::Octave {
                        points_per_octave: count,
                    })
                }
            }
            _ => Err("Unknown DC sweep mode".into()),
        }
    }
}
