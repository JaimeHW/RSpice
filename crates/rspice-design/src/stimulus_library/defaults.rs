//! What an empty source field means: one table per type and quantity.
//!
//! The netlister writes these values into a source's line when a field is
//! left empty, and the property sheets show them as the grey hint in that
//! field, both by reading this table. Two tables were the defect: a current
//! FM source's empty amplitude was hinted as 1 mA and written as 1 A.
//!
//! Each value is spelled as the line carries it (`1Meg`, never `1M`, which a
//! SPICE reader takes as milli).

use crate::schematic::component_type::ComponentType;

/// The fields a pulse writes after its two levels, with their values. An
/// empty period is left off the line, as SPICE reads a card that omits it:
/// one pulse.
const PULSE_TIMING: [(&str, &str); 6] = [
    ("td", "0"),
    ("tr", "1n"),
    ("tf", "1n"),
    ("pw", "1u"),
    ("per", ""),
    ("np", "0"),
];

/// The fields a sine writes after its offset and amplitude.
const SIN_TIMING: [(&str, &str); 4] = [
    ("freq", "1Meg"),
    ("td", "0"),
    ("theta", "0"),
    ("phase", "0"),
];

/// The fields an exponential writes after its two levels. An empty fall
/// delay leaves the fall off the line, as SPICE reads a card that omits it:
/// the source only rises.
const EXP_TIMING: [(&str, &str); 4] = [("td1", "0"), ("tau1", "1u"), ("td2", ""), ("tau2", "1u")];

/// The fields an FM source writes after its offset and amplitude.
const SFFM_REST: [(&str, &str); 6] = [
    ("fc", "1Meg"),
    ("mdi", "1"),
    ("fm", "1k"),
    ("td", "0"),
    ("phasem", "0"),
    ("phasec", "0"),
];

/// The fields an AM source writes after its offset, modulation offset and
/// amplitude.
const AM_REST: [(&str, &str); 5] = [
    ("fm", "1k"),
    ("fc", "1Meg"),
    ("td", "0"),
    ("phasem", "0"),
    ("phasec", "0"),
];

/// The fields a bit pattern writes after its high level.
const PAT_REST: [(&str, &str); 7] = [
    ("vlo", "0"),
    ("td", "0"),
    ("tr", "1n"),
    ("tf", "1n"),
    ("tsample", "1u"),
    ("data", "b0101"),
    ("repeat_count", "0"),
];

/// The fields a bit sequence writes after its high level. Its taps and its
/// jitter have no value of their own: empty taps take the standard taps of
/// the register length, and empty jitter is none.
const PRBS_REST: [(&str, &str); 7] = [
    ("vlow", "0"),
    ("td", "0"),
    ("tr", "1n"),
    ("tf", "1n"),
    ("rate", "100Meg"),
    ("seed", "1"),
    ("length", "7"),
];

/// A noise train's fields.
const TRNOISE: [(&str, &str); 7] = [
    ("na", "1n"),
    ("nt", "1u"),
    ("nalpha", "0"),
    ("namp", "0"),
    ("rtsam", "0"),
    ("rtscapt", "0"),
    ("rtsemt", "0"),
];

/// A random source's fields.
const TRRANDOM: [(&str, &str); 5] = [
    ("type", "uniform"),
    ("ts", "1u"),
    ("td", "0"),
    ("param1", "1"),
    ("param2", "0"),
];

/// A file source's modifiers, each at the value that leaves it off the line.
const PWL_FILE: [(&str, &str); 6] = [
    ("td", "0"),
    ("r", ""),
    ("tscale", "1"),
    ("vscale", "1"),
    ("toffset", "0"),
    ("voffset", "0"),
];

/// What an empty `field` of a `kind` source means, as its line spells it.
///
/// `None` for a field the type does not have, and for every field of a part
/// that is not an independent source: an RF port's fields mean what its own
/// sheet says.
///
/// An empty DC level writes no DC term on a waveform source, so its entry is
/// the empty text: an operating point then takes the waveform's value at
/// t = 0, as SPICE does, and the field shows no number the line does not
/// carry. A DC or DC / AC source's level is `0`, and so is a noise source's,
/// whose line always opens with its DC level.
#[must_use]
pub fn field_default(kind: ComponentType, field: &str) -> Option<&'static str> {
    use super::definition::StimulusFamily;
    use ComponentType as K;
    let family = StimulusFamily::of(kind)?;
    let field = field.to_ascii_lowercase();
    if field == "dc" {
        return Some(match family {
            StimulusFamily::Dc | StimulusFamily::Trnoise => "0",
            _ => "",
        });
    }
    let current = matches!(
        kind,
        K::CurrentSource
            | K::CurrentSourceAc
            | K::CurrentSourcePulse
            | K::CurrentSourceSin
            | K::CurrentSourcePwl
            | K::CurrentSourcePwlFile
            | K::CurrentSourceExp
            | K::CurrentSourceSffm
            | K::CurrentSourceAm
            | K::CurrentSourcePat
            | K::CurrentSourceNoise
            | K::CurrentSourceRandom
            | K::CurrentSourcePrbs
            | K::CurrentSourceMultiTone
    );
    // A full-scale level: 1 V for a voltage source, 1 mA for a current one.
    let full_scale = if current { "1m" } else { "1" };
    let find = |table: &[(&'static str, &'static str)]| {
        table
            .iter()
            .find(|(name, _)| *name == field)
            .map(|(_, value)| *value)
    };
    let first = |names: [&str; 2], values: [&'static str; 2]| {
        names
            .iter()
            .position(|name| *name == field)
            .map(|index| values[index])
    };
    match kind {
        K::VoltageSource | K::CurrentSource => None,
        K::VoltageSourceAc | K::CurrentSourceAc => match field.as_str() {
            "acphase" | "phase" => Some("0"),
            "ac" => Some("1"),
            _ => None,
        },
        K::VoltageSourcePulse => {
            first(["v1", "v2"], ["0", full_scale]).or_else(|| find(&PULSE_TIMING))
        }
        K::CurrentSourcePulse => {
            first(["i1", "i2"], ["0", full_scale]).or_else(|| find(&PULSE_TIMING))
        }
        K::VoltageSourceSin => first(["vo", "va"], ["0", full_scale]).or_else(|| find(&SIN_TIMING)),
        K::CurrentSourceSin => first(["io", "ia"], ["0", full_scale]).or_else(|| find(&SIN_TIMING)),
        K::VoltageSourceExp => first(["v1", "v2"], ["0", full_scale]).or_else(|| find(&EXP_TIMING)),
        K::CurrentSourceExp => first(["i1", "i2"], ["0", full_scale]).or_else(|| find(&EXP_TIMING)),
        K::VoltageSourcePwl => (field == "pwl_data").then_some("0 0 1u 1 2u 0"),
        K::CurrentSourcePwl => (field == "pwl_data").then_some("0 0 1u 1m 2u 0"),
        K::VoltageSourcePwlFile | K::CurrentSourcePwlFile => {
            find(&PWL_FILE).or_else(|| (field == "file").then_some(""))
        }
        K::VoltageSourceSffm | K::CurrentSourceSffm => {
            first(["vo", "va"], ["0", full_scale]).or_else(|| find(&SFFM_REST))
        }
        K::VoltageSourceAm | K::CurrentSourceAm => match field.as_str() {
            "vo" | "vmo" => Some("0"),
            "vma" => Some(full_scale),
            _ => find(&AM_REST),
        },
        K::VoltageSourcePat | K::CurrentSourcePat => (field == "vhi")
            .then_some(full_scale)
            .or_else(|| find(&PAT_REST)),
        K::VoltageSourceNoise | K::CurrentSourceNoise => find(&TRNOISE),
        K::VoltageSourceRandom | K::CurrentSourceRandom => find(&TRRANDOM),
        K::VoltageSourcePrbs | K::CurrentSourcePrbs => (field == "vhigh")
            .then_some(full_scale)
            .or_else(|| find(&PRBS_REST)),
        // The added tones are not a default the line falls back on: an absent
        // field is a sine with no added tones. A new source is given its
        // tone when it is made ([`created_params`]).
        K::VoltageSourceMultiTone => {
            first(["vo", "va"], ["0", full_scale]).or_else(|| find(&SIN_TIMING))
        }
        K::CurrentSourceMultiTone => {
            first(["io", "ia"], ["0", full_scale]).or_else(|| find(&SIN_TIMING))
        }
        _ => None,
    }
}

/// The tone a multi-tone source of `kind` adds when it is made, and when Add
/// adds one: twice the sine's default frequency at half its full-scale
/// amplitude, in phase. `None` for every other type.
#[must_use]
pub fn new_tone(kind: ComponentType) -> Option<[&'static str; 3]> {
    match kind {
        ComponentType::VoltageSourceMultiTone => Some(["500m", "2Meg", "0"]),
        ComponentType::CurrentSourceMultiTone => Some(["500u", "2Meg", "0"]),
        _ => None,
    }
}

/// The parameters a new source or stimulus of `kind` is made with, beyond
/// the defaults its line falls back on: a multi-tone sine's one added tone,
/// so a new multi-tone is two tones, as the type says, and the table shows
/// the tone the line plays. Empty for every other type.
#[must_use]
pub fn created_params(kind: ComponentType) -> std::collections::HashMap<String, String> {
    new_tone(kind)
        .map(|tone| ("tones".to_owned(), tone.join(" ")))
        .into_iter()
        .collect()
}

/// [`created_params`] as a parameter string.
#[must_use]
pub fn created_params_text(kind: ComponentType) -> String {
    crate::parameters::format_params_string(&created_params(kind))
}

/// [`field_default`], or the empty text for a field the table does not hold.
#[must_use]
pub fn field_default_or_empty(kind: ComponentType, field: &str) -> &'static str {
    field_default(kind, field).unwrap_or("")
}

/// `value`, or what the line plays where the field is left empty.
#[must_use]
pub fn played_value<'a>(kind: ComponentType, field: &str, value: &'a str) -> &'a str {
    if value.trim().is_empty() {
        field_default_or_empty(kind, field)
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A current source's full-scale level is a milliamp wherever the type
    /// has one, as its voltage twin's is a volt.
    #[test]
    fn a_current_sources_full_scale_level_is_a_milliamp_on_every_type() {
        for (kind, field) in [
            (ComponentType::CurrentSourcePulse, "i2"),
            (ComponentType::CurrentSourceSin, "ia"),
            (ComponentType::CurrentSourceExp, "i2"),
            (ComponentType::CurrentSourceSffm, "va"),
            (ComponentType::CurrentSourceAm, "vma"),
            (ComponentType::CurrentSourcePat, "vhi"),
        ] {
            assert_eq!(field_default(kind, field), Some("1m"), "{kind:?} {field}");
        }
        assert_eq!(
            field_default(ComponentType::CurrentSourcePwl, "pwl_data"),
            Some("0 0 1u 1m 2u 0")
        );
    }

    /// An empty DC level on a waveform source writes no DC term, so the table
    /// holds no number for it; a DC, DC / AC or noise source writes `DC 0`.
    #[test]
    fn an_empty_dc_level_is_zero_only_where_the_line_writes_zero() {
        for kind in [
            ComponentType::VoltageSourcePulse,
            ComponentType::CurrentSourceSin,
            ComponentType::VoltageSourceExp,
            ComponentType::VoltageSourcePwl,
            ComponentType::CurrentSourcePwlFile,
            ComponentType::VoltageSourceSffm,
            ComponentType::CurrentSourceAm,
            ComponentType::VoltageSourcePat,
            ComponentType::CurrentSourceRandom,
        ] {
            assert_eq!(field_default(kind, "dc"), Some(""), "{kind:?}");
        }
        for kind in [
            ComponentType::VoltageSource,
            ComponentType::CurrentSourceAc,
            ComponentType::VoltageSourceNoise,
        ] {
            assert_eq!(field_default(kind, "dc"), Some("0"), "{kind:?}");
        }
    }

    /// A new multi-tone sine is made with its one added tone stored, so every
    /// tone that plays is one the table shows; a current source's tone is in
    /// amperes. The field has no default to fall back on: an absent field is
    /// no added tone.
    #[test]
    fn a_new_multi_tone_sine_stores_the_tone_it_plays() {
        let tones = |kind| created_params(kind).get("tones").cloned();
        assert_eq!(
            tones(ComponentType::VoltageSourceMultiTone).as_deref(),
            Some("500m 2Meg 0")
        );
        assert_eq!(
            tones(ComponentType::CurrentSourceMultiTone).as_deref(),
            Some("500u 2Meg 0")
        );
        assert!(created_params(ComponentType::VoltageSourceSin).is_empty());
        assert_eq!(
            field_default(ComponentType::VoltageSourceMultiTone, "tones"),
            None
        );
    }

    /// A part that is not an independent source has no entry, whatever its
    /// fields are called: an RF port's DC voltage is empty for a pure
    /// termination, not zero.
    #[test]
    fn a_part_that_is_not_a_source_has_no_entry() {
        for field in ["dc", "ac", "td", "phase"] {
            assert_eq!(field_default(ComponentType::RfPort, field), None, "{field}");
        }
    }
}
