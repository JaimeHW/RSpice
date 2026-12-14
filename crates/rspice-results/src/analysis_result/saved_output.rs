//! Validate analysis saved-output receipts through the canonical retained-data rules.

use super::{AnalysisResult, RetainedWaveform};
use crate::dc_sweep::DcTraceView;
use crate::saved_output::SavedOutputValidationRef;

fn trace_view(waveform: &RetainedWaveform) -> DcTraceView<'_> {
    DcTraceView {
        name: &waveform.name,
        unit: waveform.unit.as_deref(),
        x: crate::dc_sweep::DcAxis::Retained(&waveform.x),
        sample_count: waveform.y.len(),
        complex: waveform.complex.is_some(),
    }
}

impl<W: AsRef<RetainedWaveform>> AnalysisResult<W> {
    /// A historical expression may have lost its unit but kept its formula.
    /// Recover it from that evidence without modifying immutable results.
    /// An unresolved expression suppresses the raw analysis default: a
    /// bare alias supplies no evidence of volts, a PSD, or decibels.
    pub fn display_unit<'a>(
        &self,
        wave: &'a RetainedWaveform,
    ) -> Option<std::borrow::Cow<'a, str>> {
        use crate::calculator::{retained, spice_parser};
        if let Some(unit) = wave.unit.as_deref() {
            return Some(std::borrow::Cow::Borrowed(unit));
        }
        let saved = self.saved_output_receipts.iter().find(|receipt| {
            receipt.output_kind == crate::saved_output::SavedOutputKind::DerivedExpression
                && (receipt.name == wave.name
                    || receipt
                        .status
                        .materialized_waveforms()
                        .any(|(name, _)| name == wave.name))
        })?;
        let inferred = spice_parser::try_parse(&saved.source_expression)
            .ok()
            .and_then(|expr| {
                retained::saved_expression_unit(&expr, self.waveform_coordinate_unit(), |signal| {
                    retained::find_waveform(&self.waveforms, signal)
                })
            });
        Some(std::borrow::Cow::Owned(inferred.unwrap_or_default()))
    }

    pub(super) fn validate_saved_output_receipts(
        &self,
        quasi_periodic_basis: Option<&[RetainedWaveform]>,
    ) -> Result<(), String> {
        SavedOutputValidationRef {
            analysis_type: self.analysis_type,
            waveforms: self.waveforms.iter().map(AsRef::as_ref).map(trace_view),
            dc_op: self.dc_op.as_ref(),
            device_op: self.device_op.as_ref(),
            result_payload: self.result_payload.as_ref(),
            saved_output_receipts: &self.saved_output_receipts,
            success: self.success,
            provenance: self.provenance.as_ref(),
        }
        .validate(quasi_periodic_basis.map(|waves| waves.iter().map(trace_view)))
    }
}
