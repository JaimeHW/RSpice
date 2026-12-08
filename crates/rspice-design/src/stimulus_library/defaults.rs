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

/// The fields a pulse writes after its two levels, with their values.
const PULSE_TIMING: [(&str, &str); 6] = [
    ("td", "0"),
    ("tr", "1n"),
    ("tf", "1n"),
    ("pw", "1u"),
    ("per", "2u"),
    ("np", "0"),
];

/// The fields a sine writes after its offset and amplitude.
const SIN_TIMING: [(&str, &str); 4] = [
    ("freq", "1Meg"),
    ("td", "0"),
    ("theta", "0"),
    ("phase", "0"),
];

/// The fields an exponential writes after its two levels.
const EXP_TIMING: [(&str, &str); 4] = [("td1", "0"), ("tau1", "1u"), ("td2", "5u"), ("tau2", "1u")];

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
/// `None` for a field the type does not have. The DC level every type
/// carries is `0`; a DC source's level is its value, `0` too.
#[must_use]
pub fn field_default(kind: ComponentType, field: &str) -> Option<&'static str> {
    use ComponentType as K;
    let field = field.to_ascii_lowercase();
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
        K::VoltageSource | K::CurrentSource => (field == "dc").then_some("0"),
        K::VoltageSourceAc | K::CurrentSourceAc => match field.as_str() {
            "dc" | "acphase" | "phase" => Some("0"),
            "ac" => Some("1"),
            _ => None,
        },
        _ if field == "dc" => Some("0"),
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
        _ => None,
    }
}

/// [`field_default`], or the empty text for a field the table does not hold.
#[must_use]
pub fn field_default_or_empty(kind: ComponentType, field: &str) -> &'static str {
    field_default(kind, field).unwrap_or("")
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

    /// Every waveform type has a DC level, and it is zero.
    #[test]
    fn every_waveform_type_has_a_zero_dc_level() {
        for kind in [
            ComponentType::VoltageSourcePulse,
            ComponentType::CurrentSourceSin,
            ComponentType::VoltageSourcePwl,
            ComponentType::CurrentSourcePwlFile,
            ComponentType::VoltageSourceNoise,
            ComponentType::CurrentSourceRandom,
        ] {
            assert_eq!(field_default(kind, "dc"), Some("0"), "{kind:?}");
        }
    }
}
