//! The fields an analysis cannot run without, named for what reads them: an
//! analysis's row says what it needs from this, never from the words of the
//! refusal its form shows.

use crate::analysis_draft::AnalysisDraft;

/// A field an analysis's form refuses to run without while it is empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequiredField {
    StopTime,
    StepTime,
    StartTime,
    SweepSource,
    NestedSweepSource,
    InputNode,
    InputSource,
    OutputNode,
    OutputNodeOrExpression,
    OutputExpression,
    PeriodicToneSource,
    OscillatorNode,
    LoopProbe,
}

impl RequiredField {
    /// The field with its article, as a sentence names it: "a stop time",
    /// "an input source".
    #[must_use]
    pub const fn named(self) -> &'static str {
        match self {
            Self::StopTime => "a stop time",
            Self::StepTime => "a step time",
            Self::StartTime => "a start time",
            Self::SweepSource => "a sweep source",
            Self::NestedSweepSource => "a nested sweep source",
            Self::InputNode => "an input node",
            Self::InputSource => "an input source",
            Self::OutputNode => "an output node",
            Self::OutputNodeOrExpression => "an output node or expression",
            Self::OutputExpression => "an output expression",
            Self::PeriodicToneSource => "a periodic tone source",
            Self::OscillatorNode => "an oscillator node",
            Self::LoopProbe => "a loop probe",
        }
    }
}

impl AnalysisDraft {
    /// The first field this draft leaves empty that its form will not run
    /// without, in the order the form checks them. `None` where every such
    /// field is filled, and for a kind whose form requires none of these.
    /// Whether the form refuses the draft is its validation's to say: this
    /// names the field, for a draft the validation refuses.
    #[must_use]
    pub fn missing_required_field(&self) -> Option<RequiredField> {
        use RequiredField as Field;

        let empty = |value: &str| value.trim().is_empty();
        let first = |fields: &[(bool, Field)]| {
            fields
                .iter()
                .find(|(missing, _)| *missing)
                .map(|(_, field)| *field)
        };
        match self {
            Self::Transient(tran) => first(&[
                (empty(&tran.stop), Field::StopTime),
                (empty(&tran.step), Field::StepTime),
                (empty(&tran.start), Field::StartTime),
            ]),
            Self::DcSweep(dc) => first(&[
                (empty(&dc.source), Field::SweepSource),
                (dc.nested && empty(&dc.source2), Field::NestedSweepSource),
            ]),
            Self::Noise(noise) => first(&[
                (empty(&noise.output), Field::OutputNodeOrExpression),
                (empty(&noise.input), Field::InputSource),
            ]),
            Self::PoleZero(pz) => first(&[
                (empty(&pz.input_pos), Field::InputNode),
                (empty(&pz.output_pos), Field::OutputNode),
            ]),
            Self::Sensitivity(sens) => {
                first(&[(empty(&sens.output_expr), Field::OutputExpression)])
            }
            // A driven steady state needs a tone, which the form reads as a
            // list; an autonomous one needs the node it watches.
            Self::Pss(pss) => first(&[
                (
                    !pss.osc_mode && pss.tone_sources.split([',', ';']).all(empty),
                    Field::PeriodicToneSource,
                ),
                (pss.osc_mode && empty(&pss.osc_node), Field::OscillatorNode),
            ]),
            Self::Stb(stb) | Self::Hbstb(stb) => {
                first(&[(empty(&stb.probe_source), Field::LoopProbe)])
            }
            Self::Pstb(pstb) => first(&[(empty(&pstb.probe), Field::LoopProbe)]),
            Self::Pac(pac) | Self::Hbac(pac) => first(&[
                (empty(&pac.input_source), Field::InputSource),
                (empty(&pac.output_node), Field::OutputNode),
            ]),
            // Only noise referred to the input names an input source.
            Self::Pnoise(pnoise) => first(&[
                (empty(&pnoise.output_node), Field::OutputNode),
                (
                    pnoise.noise_ref_idx == 1 && empty(&pnoise.input_source),
                    Field::InputSource,
                ),
            ]),
            Self::Pxf(pxf) => first(&[
                (empty(&pxf.output_node), Field::OutputNode),
                (empty(&pxf.input_source), Field::InputSource),
            ]),
            Self::Fourier(fourier) => first(&[(empty(&fourier.output_node), Field::OutputNode)]),
            _ => None,
        }
    }
}
