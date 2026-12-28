//! What an analysis's X axis measures: one answer for its sheet, its printed
//! page, a saved page, a published file and the Data browser.

use crate::analysis_type::AnalysisType;
use std::borrow::Cow;

/// The quantity an analysis's samples are laid out against.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SweepAxis {
    /// A source, a parameter or a coordinate as its deck or its file writes
    /// it; else the kind of quantity the analysis runs over, `Frequency`.
    pub name: String,
    /// Whether the deck or the file gives the name, so its spelling is kept.
    pub named: bool,
    /// The unit of the values, empty where nothing states one.
    pub unit: String,
    /// Whether the values are spaced by a constant factor.
    pub logarithmic: bool,
}

impl SweepAxis {
    /// The name inside a sentence: a kind of quantity as the common noun it
    /// is, any other name as it is written.
    #[must_use]
    pub fn noun(&self) -> Cow<'_, str> {
        if self.named {
            Cow::Borrowed(&self.name)
        } else {
            Cow::Owned(self.name.to_lowercase())
        }
    }
}

impl AnalysisType {
    /// What an analysis of this kind runs over, where its result names
    /// nothing nearer. A DC sweep runs over a source, a parameter or the
    /// temperature, so its kind states no unit.
    #[must_use]
    pub fn sweep_axis(self) -> SweepAxis {
        let (name, unit) = match self {
            Self::DcSweep => ("Sweep", ""),
            _ => {
                let (name, unit, ..) = self.axis_info();
                (name, unit)
            }
        };
        SweepAxis {
            name: name.to_owned(),
            named: false,
            unit: unit.to_owned(),
            logarithmic: self.runs_over_frequency() && !self.has_linear_frequency_axis(),
        }
    }

    /// Whether the samples of this kind of analysis are laid out against a
    /// frequency, absolute or measured from a carrier.
    #[must_use]
    pub const fn runs_over_frequency(self) -> bool {
        self.is_frequency_sweep()
            || matches!(
                self,
                Self::Noise | Self::Pnoise | Self::Hbnoise | Self::Qpnoise
            )
    }
}

#[cfg(all(test, feature = "engine-evidence"))]
mod tests {
    use super::*;
    use crate::analysis_payload::AnalysisResultPayload;
    use crate::analysis_result::AnalysisResult;
    use crate::dc_sweep::{
        DcCurveSelection, DcSweepDirection, DcSweepEvidence, DcSweepFamily, DcSweepQuantity,
    };

    fn swept(source: &str, unit: Option<&str>) -> SweepAxis {
        let mut analysis: AnalysisResult = AnalysisResult::new(1, AnalysisType::DcSweep, "DC", 0.0);
        analysis.result_payload = Some(AnalysisResultPayload::DcSweep {
            evidence: std::sync::Arc::new(DcSweepEvidence {
                source: source.to_owned(),
                unit: unit.map(str::to_owned),
                direction: DcSweepDirection::Ascending,
                quantities: vec![DcSweepQuantity::NodeVoltage("out".to_owned())],
                family: DcSweepFamily::Single,
                selection: DcCurveSelection::All,
            }),
        });
        assert_eq!(analysis.waveform_coordinate_unit(), unit);
        analysis.sweep_axis()
    }

    #[test]
    fn a_sweep_is_named_by_what_it_swept() {
        let axis = |name: &str, unit: &str| SweepAxis {
            name: name.to_owned(),
            named: true,
            unit: unit.to_owned(),
            logarithmic: false,
        };
        assert_eq!(swept("TEMP", Some("\u{b0}C")), axis("TEMP", "\u{b0}C"));
        assert_eq!(swept("I1", Some("A")), axis("I1", "A"));
        // A parameter states no unit, whatever its first letter is.
        assert_eq!(swept("vscale", None), axis("vscale", ""));
        assert_eq!(swept("vscale", None).noun(), "vscale");
    }

    #[test]
    fn a_variable_sweep_is_ruled_as_its_values_are_spaced() {
        for (variable, logarithmic, name, noun, unit) in [
            ("TEMP", false, "Temperature", "temperature", "\u{b0}C"),
            ("rload", true, "rload", "rload", ""),
        ] {
            let mut analysis: AnalysisResult = AnalysisResult::new(1, AnalysisType::Ac, "AC", 0.0);
            analysis.result_payload = Some(AnalysisResultPayload::SweptVariable {
                variable: variable.to_owned(),
                frequency_hz: 1.0e3,
                logarithmic,
            });
            let axis = analysis.sweep_axis();
            assert_eq!(
                (axis.name.as_str(), axis.noun().as_ref(), axis.unit.as_str()),
                (name, noun, unit)
            );
            assert_eq!(axis.logarithmic, logarithmic);
        }
    }

    #[test]
    fn a_frequency_is_ruled_in_decades_unless_it_runs_through_zero() {
        for (kind, unit, logarithmic) in [
            (AnalysisType::Ac, "Hz", true),
            (AnalysisType::Pnoise, "Hz", true),
            (AnalysisType::Qpac, "Hz", false),
            (AnalysisType::Qpnoise, "Hz", false),
            (AnalysisType::Transient, "s", false),
            (AnalysisType::DcSweep, "", false),
        ] {
            let axis = kind.sweep_axis();
            assert_eq!((axis.unit.as_str(), axis.logarithmic), (unit, logarithmic));
        }
    }
}
