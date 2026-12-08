//! What a stimulus owns, and what the source following it keeps.
//!
//! A stimulus owns what a source *drives*: the DC level, the AC magnitude and
//! phase, the distortion tones, the waveform's type and every field of its
//! shape, and a file type's stored data. The source owns what it *is*: its
//! name, terminals and position (fields of the component, never parameters),
//! its series resistance, parallel resistance and capacitance, the noise
//! switch on those parasitic resistors, its model library and corner, and its
//! multiplier (a typed field of the component).
//!
//! This is the one place the split is written. The netlister, the drive
//! resolver, Use, Make local copy and Save as stimulus all read it, so a
//! source can never lose its series resistance to a stimulus or carry a
//! waveform field past the stimulus it follows.
//!
//! The noise switch (`isnoisy`) is the source's: on every type the netlister
//! writes it as `NOISY=0` on the source's own parasitic resistors, and that is
//! all the engine reads it for. The Noise type has no switch of its own.

use crate::schematic::component_type::ComponentType;

use super::definition::StimulusFamily;

/// Which side of the split a parameter belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    /// The stimulus owns it: a follower reads it from its stimulus.
    Stimulus,
    /// The source owns it, whatever drives the source.
    Source,
}

/// Parameters a source keeps whatever drives it, on either quantity.
///
/// A current source has no series resistance: wrapping one in series would
/// change the node topology, so the netlister refuses `rs` on it.
const SOURCE_FIELDS: [&str; 6] = [
    "rs",
    "rp",
    "cpar",
    "isnoisy",
    "model_library",
    "model_corner",
];

/// Driven fields every type carries beside its shape: the small-signal drive
/// and the two distortion tones.
const SHARED_DRIVE_FIELDS: [&str; 6] = [
    "ac",
    "acphase",
    "distof1_mag",
    "distof1_phase",
    "distof2_mag",
    "distof2_phase",
];

/// Who owns one parameter, by its name.
#[must_use]
pub fn owner(parameter: &str) -> Owner {
    if SOURCE_FIELDS
        .iter()
        .any(|field| field.eq_ignore_ascii_case(parameter))
    {
        Owner::Source
    } else {
        Owner::Stimulus
    }
}

/// The parameters a source of this type keeps whatever drives it.
#[must_use]
pub fn source_fields(kind: ComponentType) -> &'static [&'static str] {
    match super::definition::StimulusKind::of(kind) {
        Some(super::definition::StimulusKind::Current) => &SOURCE_FIELDS[1..],
        _ => &SOURCE_FIELDS,
    }
}

/// Whether a driven field is one every type carries, so a type change keeps
/// it: the small-signal drive, the distortion tones and the DC level.
#[must_use]
pub fn is_shared_drive_field(parameter: &str) -> bool {
    parameter.eq_ignore_ascii_case("dc")
        || SHARED_DRIVE_FIELDS
            .iter()
            .any(|field| field.eq_ignore_ascii_case(parameter))
}

/// The driven fields every type carries beside its shape.
#[must_use]
pub const fn shared_drive_fields() -> &'static [&'static str] {
    &SHARED_DRIVE_FIELDS
}

/// The shape fields of one source type, as its parameter string spells them.
///
/// Every type but DC / AC also carries the DC level `dc`, which the line writes
/// as `DC <level>` ahead of the waveform: the operating point reads it, and a
/// transient run starts from the waveform. The DC / AC type keeps its level
/// in the primary value instead. SFFM, AM, PAT, TRNOISE and TRRANDOM keep the
/// `V`-prefixed spellings on current sources too, so one list serves both
/// quantities.
#[must_use]
pub fn family_fields(kind: ComponentType) -> &'static [&'static str] {
    const SFFM: &[&str] = &[
        "dc", "vo", "va", "fc", "mdi", "fm", "td", "phasem", "phasec",
    ];
    const AM: &[&str] = &[
        "dc", "vo", "vmo", "vma", "fm", "fc", "td", "phasem", "phasec",
    ];
    const PAT: &[&str] = &[
        "dc",
        "vhi",
        "vlo",
        "td",
        "tr",
        "tf",
        "tsample",
        "data",
        "repeat_count",
    ];
    const TRNOISE: &[&str] = &[
        "dc", "na", "nt", "nalpha", "namp", "rtsam", "rtscapt", "rtsemt",
    ];
    const TRRANDOM: &[&str] = &["dc", "type", "ts", "td", "param1", "param2"];
    const PRBS: &[&str] = &[
        "dc", "vlow", "vhigh", "rate", "td", "tr", "tf", "length", "seed", "taps", "rjrms",
        "rjseed", "pjamp", "pjfreq", "pjtype",
    ];
    const PWL: &[&str] = &["dc", "pwl_data", "td", "r"];
    const PWL_FILE: &[&str] = &[
        "dc", "file", "td", "r", "tscale", "vscale", "toffset", "voffset", "chan",
    ];
    const BIAS_AC: &[&str] = &["dc", "phase"];
    const VOLTAGE_PULSE: &[&str] = &[
        "dc", "v1", "v2", "td", "tr", "tf", "pw", "per", "period", "phase", "np",
    ];
    const CURRENT_PULSE: &[&str] = &[
        "dc", "i1", "i2", "td", "tr", "tf", "pw", "per", "period", "phase", "np",
    ];

    match kind {
        ComponentType::VoltageSource | ComponentType::CurrentSource => &[],
        ComponentType::VoltageSourceAc | ComponentType::CurrentSourceAc => BIAS_AC,
        ComponentType::VoltageSourcePulse => VOLTAGE_PULSE,
        ComponentType::CurrentSourcePulse => CURRENT_PULSE,
        ComponentType::VoltageSourceSin => {
            &["dc", "vo", "va", "freq", "td", "theta", "phase", "ncycles"]
        }
        ComponentType::CurrentSourceSin => {
            &["dc", "io", "ia", "freq", "td", "theta", "phase", "ncycles"]
        }
        ComponentType::VoltageSourcePwl | ComponentType::CurrentSourcePwl => PWL,
        ComponentType::VoltageSourcePwlFile | ComponentType::CurrentSourcePwlFile => PWL_FILE,
        ComponentType::VoltageSourceExp => &[
            "dc", "v1", "v2", "td1", "tau1", "td2", "tau2", "period", "count",
        ],
        ComponentType::CurrentSourceExp => &[
            "dc", "i1", "i2", "td1", "tau1", "td2", "tau2", "period", "count",
        ],
        ComponentType::VoltageSourceSffm | ComponentType::CurrentSourceSffm => SFFM,
        ComponentType::VoltageSourceAm | ComponentType::CurrentSourceAm => AM,
        ComponentType::VoltageSourcePat | ComponentType::CurrentSourcePat => PAT,
        ComponentType::VoltageSourceNoise | ComponentType::CurrentSourceNoise => TRNOISE,
        ComponentType::VoltageSourceRandom | ComponentType::CurrentSourceRandom => TRRANDOM,
        ComponentType::VoltageSourcePrbs | ComponentType::CurrentSourcePrbs => PRBS,
        ComponentType::VoltageSourceMultiTone => {
            &["dc", "vo", "va", "freq", "td", "theta", "phase", "tones"]
        }
        ComponentType::CurrentSourceMultiTone => {
            &["dc", "io", "ia", "freq", "td", "theta", "phase", "tones"]
        }
        _ => &[],
    }
}

/// The level fields one type spells per quantity, as (voltage, current)
/// pairs. A quantity switch renames them so the line stays one the netlister
/// accepts.
#[must_use]
pub const fn quantity_field_renames(
    family: StimulusFamily,
) -> &'static [(&'static str, &'static str)] {
    match family {
        StimulusFamily::Pulse | StimulusFamily::Exp => &[("v1", "i1"), ("v2", "i2")],
        StimulusFamily::Sin | StimulusFamily::MultiTone => &[("vo", "io"), ("va", "ia")],
        _ => &[],
    }
}

/// A parameter string split into the part a stimulus owns and the part the
/// source keeps, each in the same entry order the text had.
#[must_use]
pub fn split(params: &str) -> (String, String) {
    let mut driven = Vec::new();
    let mut own = Vec::new();
    for entry in crate::parameters::parameter_entries(params).flatten() {
        match owner(entry.key) {
            Owner::Stimulus => driven.push(entry.raw),
            Owner::Source => own.push(entry.raw),
        }
    }
    (driven.join(" "), own.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_source_keeps_its_parasitics_noise_switch_and_model() {
        let (driven, own) =
            split("v2=5 ac=1 acphase=90 rs=50 rp=1Meg cpar=1p isnoisy=false distof1_mag=0.1");
        assert_eq!(driven, "v2=5 ac=1 acphase=90 distof1_mag=0.1");
        assert_eq!(own, "rs=50 rp=1Meg cpar=1p isnoisy=false");
        assert_eq!(owner("model_library"), Owner::Source);
        assert_eq!(owner("MODEL_CORNER"), Owner::Source);
        assert_eq!(owner("dc"), Owner::Stimulus);
    }

    #[test]
    fn a_current_source_keeps_no_series_resistance() {
        assert!(!source_fields(ComponentType::CurrentSourcePulse).contains(&"rs"));
        assert!(source_fields(ComponentType::VoltageSourcePulse).contains(&"rs"));
    }

    #[test]
    fn every_waveform_type_but_dc_ac_carries_a_dc_level() {
        for family in StimulusFamily::ALL {
            for kind in [
                super::super::definition::StimulusKind::Voltage,
                super::super::definition::StimulusKind::Current,
            ] {
                let component_type = family.component_type(kind);
                assert_eq!(
                    family_fields(component_type).contains(&"dc"),
                    family != StimulusFamily::Dc,
                    "{component_type:?}"
                );
            }
        }
    }
}
