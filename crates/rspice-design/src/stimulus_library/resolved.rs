//! Read an independent source after the library and the active test have
//! supplied its drive. No mutation of the placed component or file I/O.

use super::{defaults::field_default_or_empty, definition::StimulusFamily};
use crate::parameters::{parse_params_string, source_value_is_zero_or_blank};
use crate::properties::component::get_primary_property_name;
use crate::properties::pwl_table::{self, Reading};
use crate::schematic::{component::Component, component_type::ComponentType};
use std::collections::HashMap;

#[derive(Debug, PartialEq)]
pub enum SourceTiming {
    Static,
    Ac,
    /// A useful interval in seconds, or a period when the source repeats.
    Waveform {
        span: f64,
        repeats: bool,
    },
    /// File data or expressions whose timing is not known on the UI thread.
    NeedsStop,
}

pub struct ResolvedSource<'a> {
    pub kind: ComponentType,
    pub params: HashMap<String, String>,
    pub value: &'a str,
}

impl<'a> ResolvedSource<'a> {
    pub fn new(component: &'a Component) -> Self {
        Self {
            kind: component.kind,
            params: parse_params_string(&component.params),
            value: component.value.trim(),
        }
    }

    pub fn field(&self, key: &str) -> &str {
        let primary = get_primary_property_name(self.kind);
        let param = self
            .params
            .get(key)
            .or_else(|| match key {
                "ac" => self
                    .params
                    .get("acmag")
                    .or_else(|| self.params.get("ac_mag")),
                "acphase" => self.params.get("phase"),
                "per" => self.params.get("period"),
                _ => None,
            })
            .map(|s| s.trim())
            .filter(|s| !s.is_empty());
        // Dedicated AC and DC sources use their positional value. A waveform
        // can carry named fields instead of the positional spelling.
        if key == primary
            && !self.value.is_empty()
            && (param.is_none() || matches!(key, "dc" | "ac"))
        {
            self.value
        } else {
            param.unwrap_or_else(|| field_default_or_empty(self.kind, key))
        }
    }

    pub fn primary(&self) -> &str {
        self.field(get_primary_property_name(self.kind))
    }

    /// The number at a field of an older whole-value waveform, or the
    /// authored field with the same default that supplies its netlist card.
    fn number(&self, key: &str, literal: &str, index: usize) -> Option<f64> {
        let positional = self
            .value
            .split_once('(')
            .filter(|(head, _)| head.trim().eq_ignore_ascii_case(literal))
            .and_then(|(_, rest)| fields(rest.trim_end_matches(')')).nth(index));
        let text = if self.params.contains_key(key) {
            self.field(key)
        } else {
            positional.unwrap_or_else(|| self.field(key))
        };
        seconds_or_frequency(text)
    }

    pub fn timing(&self) -> SourceTiming {
        use StimulusFamily as F;
        let Some(family) = F::of(self.kind) else {
            return SourceTiming::Static;
        };
        if family == F::Dc {
            let ac = self.field("ac");
            return if source_value_is_zero_or_blank(ac)
                || matches!(pwl_table::reading(ac), Reading::Number(0.0))
            {
                SourceTiming::Static
            } else {
                SourceTiming::Ac
            };
        }
        match self.waveform_span(family) {
            Some((span, repeats)) if span > 0.0 && span.is_finite() => {
                SourceTiming::Waveform { span, repeats }
            }
            _ => SourceTiming::NeedsStop,
        }
    }

    fn waveform_span(&self, family: StimulusFamily) -> Option<(f64, bool)> {
        use StimulusFamily as F;
        let n = |key, family, index| self.number(key, family, index);
        Some(match family {
            F::Dc | F::PwlFile | F::WaveFile => return None,
            F::Pulse => {
                let period = n("per", "PULSE", 6).or_else(|| n("period", "PULSE", 6));
                if let Some(period) = period.filter(|p| *p > 0.0) {
                    (period, true)
                } else if self.field("per").is_empty() && self.field("period").is_empty() {
                    (
                        n("td", "PULSE", 2)?
                            + n("tr", "PULSE", 3)?
                            + n("tf", "PULSE", 4)?
                            + n("pw", "PULSE", 5)?,
                        false,
                    )
                } else {
                    return None;
                }
            }
            F::Sin | F::MultiTone => {
                let mut freq = n("freq", "SIN", 2)?;
                for tone in crate::properties::tone_rows(self.field("tones")) {
                    freq = freq.min(seconds_or_frequency(tone.get(1)?)?);
                }
                (1.0 / freq, family == F::Sin)
            }
            F::Pwl => {
                let table = self.primary();
                let table = table
                    .split_once('(')
                    .filter(|(head, _)| head.trim().eq_ignore_ascii_case("PWL"))
                    .map_or(table, |(_, rest)| rest.trim_end_matches(')'));
                // The table reader keeps spaces within parameter expressions
                // and accepts deck units such as ms.
                let tokens = pwl_table::tokens(table);
                let [.., last, _] = tokens.as_slice() else {
                    return None;
                };
                let Reading::Number(last) = pwl_table::reading(last) else {
                    return None;
                };
                let td = if self.field("td").is_empty() {
                    0.0
                } else {
                    n("td", "", 0)?
                };
                (td + last, false)
            }
            F::Exp => {
                if let Some(period) = n("period", "EXP", 6) {
                    (period, true)
                } else if !self.field("period").is_empty() {
                    return None;
                } else {
                    let rise = n("td1", "EXP", 2)? + n("tau1", "EXP", 3)?;
                    let fall = match n("td2", "EXP", 4) {
                        Some(delay) => delay + n("tau2", "EXP", 5)?,
                        None if self.field("td2").is_empty() => 0.0,
                        None => return None,
                    };
                    (rise.max(fall), false)
                }
            }
            F::Sffm => (1.0 / n("fm", "SFFM", 4)?.min(n("fc", "SFFM", 2)?), false),
            F::Am => (1.0 / n("fm", "AM", 3)?.min(n("fc", "AM", 4)?), false),
            F::Pat => {
                let count = self.field("data").trim_start_matches(['B', 'b']).len();
                (
                    n("td", "PAT", 2)?
                        + n("tsample", "PAT", 5)? * f64::from(u32::try_from(count).ok()?),
                    false,
                )
            }
            F::Prbs => (n("td", "LFSR", 2)? + 16.0 / n("rate", "LFSR", 5)?, false),
            F::Trnoise => (16.0 * n("nt", "TRNOISE", 1)?, false),
            F::Trrandom => (
                n("td", "TRRANDOM", 2)? + 16.0 * n("ts", "TRRANDOM", 1)?,
                false,
            ),
        })
    }
}

fn fields(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| ch.is_whitespace() || ch == ',')
        .filter(|s| !s.is_empty())
}

fn seconds_or_frequency(text: &str) -> Option<f64> {
    match pwl_table::reading(text) {
        Reading::Number(n) if n.is_finite() => Some(n),
        _ => None,
    }
}
