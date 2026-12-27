//! Independent source fields shared by direct steps and deferred instance bindings.

use super::SourceSpec;
use crate::Value;

impl SourceSpec {
    /// Apply one canonical source field after the source's own expressions
    /// and the current multipliers of all enclosing instances are known.
    #[doc(hidden)]
    pub fn set_step_field(
        &mut self,
        field: &str,
        value: Value,
        multiplier: Value,
    ) -> Result<(), String> {
        use SourceSpec::{
            Ac, AcTransient, Dc, DcAc, DcAcTransient, DcTransient, Distortion, MultiTone, Pat,
            RfPort, Sin,
        };
        // A wrapper's port and distortion tones are independent of these fields.
        if let Distortion { inner, .. } | RfPort { inner, .. } = self {
            return inner.set_step_field(field, value, multiplier);
        }
        let value = match field {
            "DC" | "AC" | "V0" | "VA" | "VHI" | "VLO" => value * multiplier,
            _ => value,
        };
        if !value.is_finite() {
            return Err(format!(
                "Source step parameter '{field}' has a non-finite effective value"
            ));
        }
        match field {
            "DC" => match self {
                Dc(_) | DcAc { .. } | DcTransient { .. } | DcAcTransient { .. }
                | AcTransient { .. } => self.set_dc_value(value),
                _ => return Err("Stepping source VALUE/DC is supported for DC, DC+AC, DC+transient, and DC+AC+transient source definitions only".into()),
            },
            // AC phase is entered in degrees and stored in radians.
            "AC" | "ACPHASE" => {
                let (magnitude, phase) = match self {
                    Ac { magnitude, phase } => (*magnitude, *phase),
                    DcAc { ac_magnitude, ac_phase, .. }
                    | AcTransient { ac_magnitude, ac_phase, .. }
                    | DcAcTransient { ac_magnitude, ac_phase, .. } => (*ac_magnitude, *ac_phase),
                    _ => (0., 0.),
                };
                let (magnitude, phase) = if field == "ACPHASE" {
                    (magnitude, value.to_radians())
                } else {
                    (value, phase)
                };
                *self = std::mem::replace(self, Dc(0.)).with_ac(magnitude, phase);
            }
            _ => {
                let waveform = match self {
                    DcTransient { transient, .. } | AcTransient { transient, .. }
                    | DcAcTransient { transient, .. } => transient.as_mut(),
                    other => other,
                };
                match (waveform, field) {
                    (Sin { offset, .. }, "V0") => *offset = value,
                    (Sin { amplitude, .. }, "VA") => *amplitude = value,
                    (Sin { frequency, .. }, "FREQ") => *frequency = value,
                    (Sin { delay, .. } | Pat { delay, .. }, "TD") => *delay = value,
                    (Sin { damping, .. }, "THETA") => *damping = value,
                    (Sin { phase, .. }, "PHASE") => *phase = value.to_radians(),
                    (MultiTone(source), "V0") => source.offset = value,
                    (MultiTone(source), "TD") => source.delay = value,
                    (MultiTone(source), "THETA") => source.damping = value,
                    (MultiTone(source), "VA") => source.tones_mut()[0].amplitude = value,
                    (MultiTone(source), "FREQ") => {
                        if value <= 0. {
                            return Err(format!("a stepped tone frequency must be positive, got {value}"));
                        }
                        source.tones_mut()[0].frequency = value;
                    }
                    (MultiTone(source), "PHASE") => source.tones_mut()[0].phase = value.to_radians(),
                    (Pat { vhi, .. }, "VHI") => *vhi = value,
                    (Pat { vlo, .. }, "VLO") => *vlo = value,
                    (Pat { .. }, "TR" | "TF" | "TSAMPLE") if value <= 0. => {
                        return Err(format!("PAT {field} must be positive"));
                    }
                    (Pat { rise, .. }, "TR") => *rise = value,
                    (Pat { fall, .. }, "TF") => *fall = value,
                    (Pat { sample, .. }, "TSAMPLE") => *sample = value,
                    (_, "VHI" | "VLO" | "TR" | "TF" | "TSAMPLE") => {
                        return Err(format!("Source step parameter '{field}' requires a PAT source"));
                    }
                    (_, "V0" | "VA" | "FREQ" | "TD" | "THETA" | "PHASE") => {
                        return Err(format!("Source step parameter '{field}' requires a SIN source"));
                    }
                    _ => return Err(format!("Unsupported source step parameter '{field}'; use DC, VALUE, AC, ACMAG, ACPHASE, SIN parameters V0, VO, VA, FREQ, TD, THETA, PHASE, or PAT parameters VHI, VLO, TD, TR, TF, TSAMPLE")),
                }
            }
        }
        Ok(())
    }
}
