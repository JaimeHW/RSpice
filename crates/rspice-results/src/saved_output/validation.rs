//! Receipt and materialization validation against borrowed retained data.

use super::*;
use crate::analysis_payload::AnalysisResultPayload;
use crate::analysis_type::AnalysisType;
use crate::dc_sweep::{DcSweepFamily, DcTraceView};
use crate::operating_point::DcOpResult;
use crate::provenance::AnalysisResultProvenance;
use std::collections::{HashMap, HashSet};

/// Borrowed evidence used to authenticate saved-output receipts without copying samples.
pub struct SavedOutputValidationRef<'a, I> {
    pub analysis_type: AnalysisType,
    pub waveforms: I,
    pub dc_op: Option<&'a DcOpResult>,
    /// The operating point's device report, whose quantities an output may
    /// read beside the point's voltages and currents.
    pub device_op: Option<&'a rspice_core::circuit::DeviceOpReport>,
    pub result_payload: Option<&'a AnalysisResultPayload>,
    pub saved_output_receipts: &'a [SavedOutputReceipt],
    pub success: bool,
    pub provenance: Option<&'a AnalysisResultProvenance>,
}

impl<'a, I> SavedOutputValidationRef<'a, I>
where
    I: Iterator<Item = DcTraceView<'a>> + Clone,
{
    pub fn validate<J>(&self, quasi_periodic_basis: Option<J>) -> Result<(), String>
    where
        J: Iterator<Item = DcTraceView<'a>> + Clone,
    {
        if self.saved_output_receipts.is_empty() {
            return Ok(());
        }
        if self.saved_output_receipts.iter().any(|receipt| {
            matches!(
                receipt.status,
                SavedOutputMaterializationStatus::MaterializedDcFamily { .. }
            )
        }) {
            let Some(AnalysisResultPayload::DcSweep { evidence }) = &self.result_payload else {
                return Err("saved-output DC members need the DC sweep results".to_owned());
            };
            evidence.validate()?;
        }
        let waveforms = self
            .waveforms
            .clone()
            .map(|waveform| (waveform.name, waveform))
            .collect::<HashMap<_, _>>();
        let mut identities = HashSet::new();
        let mut digests = HashSet::new();
        let mut raw_dc_axis: Option<crate::dc_sweep::DcAxis<'_>> = None;
        for receipt in self.saved_output_receipts {
            if let Some(unit) = &receipt.scalar_unit {
                if receipt.value().is_none() {
                    return Err("a saved-output scalar unit requires a scalar value".to_owned());
                }
                unit.validate()?;
            }
            if receipt.output_kind != SavedOutputKind::DerivedExpression
                && !receipt.complex_policy.reads_magnitudes()
            {
                return Err(
                    "complex expression policy applies only to derived-output receipts".to_owned(),
                );
            }
            if let Some(scalar) = receipt.value() {
                let placed = match &receipt.status {
                    SavedOutputMaterializationStatus::Materialized { sample_count, .. } => {
                        self.analysis_type == AnalysisType::DcOp && *sample_count == 1
                    }
                    _ => receipt.output_kind == SavedOutputKind::DerivedExpression,
                };
                if !placed || !scalar.value().is_finite() {
                    return Err(
                        "a saved-output value belongs to an expression or an operating point \
                         and must be finite"
                            .to_owned(),
                    );
                }
            }
            if let Some(bindings) = &receipt.source_bindings {
                bindings.validate(receipt, self, quasi_periodic_basis.as_ref())?;
            }
            if !identities.insert(receipt.output_id) {
                return Err(format!(
                    "duplicate saved-output identity {}",
                    receipt.output_id
                ));
            }
            if !digests.insert(receipt.contract_digest) {
                return Err(format!(
                    "duplicate saved-output contract digest {}",
                    receipt.contract_digest
                ));
            }
            if receipt.name.trim().is_empty() || receipt.source_expression.trim().is_empty() {
                return Err(
                    "saved-output receipt has an empty name or source expression".to_owned(),
                );
            }
            if self
                .provenance
                .as_ref()
                .is_some_and(|source| receipt.analysis_id != source.source_instance_id())
            {
                return Err("saved output belongs to a different analysis".to_owned());
            }
            for (name, count) in receipt.status.materialized_waveforms() {
                let waveform = waveforms.get(name).ok_or_else(|| {
                    format!("saved output names signal '{name}', which is missing")
                })?;
                if usize::try_from(count).ok() != Some(waveform.x.len()) {
                    return Err(format!(
                        "saved-output sample count does not match waveform '{name}'"
                    ));
                }
            }
            match &receipt.status {
                SavedOutputMaterializationStatus::MaterializedDcFamily { members } => {
                    let Some(AnalysisResultPayload::DcSweep { evidence }) = &self.result_payload
                    else {
                        return Err("saved-output DC members need the DC sweep results".to_owned());
                    };
                    if self.analysis_type != AnalysisType::DcSweep
                        || matches!(evidence.family, DcSweepFamily::Single)
                        || members.is_empty()
                        || members.len() != evidence.member_count()
                    {
                        return Err(
                            "saved-output members do not cover their declared DC family".to_owned()
                        );
                    }
                    for (index, member) in members.iter().enumerate() {
                        if member.member != index
                            || member.waveform_name
                                != evidence.member_trace_name(&receipt.name, index)
                            || member.sample_count == 0
                        {
                            return Err("saved-output DC member identity, name, or sample count is inconsistent".to_owned());
                        }
                        if receipt.output_kind == SavedOutputKind::RawVoltageOrCurrent {
                            let waveform = &waveforms[member.waveform_name.as_str()];
                            // A module's variable is in the units its module
                            // states; every other raw probe is a voltage or a
                            // current.
                            let unit = raw_probe_unit(&receipt.source_expression);
                            if unit.is_none()
                                && device_trace_probe(&receipt.source_expression).is_none()
                            {
                                return Err(
                                    "saved-output DC raw probe has no voltage/current identity"
                                        .to_owned(),
                                );
                            }
                            if unit.is_some_and(|unit| waveform.unit != Some(unit))
                                || waveform.complex
                            {
                                return Err(
                                    "saved-output DC raw member has an inconsistent quantity"
                                        .to_owned(),
                                );
                            }
                            let x = waveform.x;
                            if let Some(axis) = raw_dc_axis {
                                if !axis.same_as(x) {
                                    return Err(
                                        "saved-output DC raw members have different primary axes"
                                            .to_owned(),
                                    );
                                }
                            } else {
                                evidence.validate_curve_axis(x)?;
                                raw_dc_axis = Some(x);
                            }
                        }
                    }
                }
                SavedOutputMaterializationStatus::Deferred if receipt.save => {
                    return Err("saved output was left to compute later, but its save setting needs it computed during the run".to_owned());
                }
                SavedOutputMaterializationStatus::Unavailable { reason }
                    if reason.trim().is_empty() =>
                {
                    return Err(
                        "saved-output receipt has an empty unavailability reason".to_owned()
                    );
                }
                SavedOutputMaterializationStatus::Materialized { .. }
                | SavedOutputMaterializationStatus::Evaluated { .. }
                | SavedOutputMaterializationStatus::Deferred
                | SavedOutputMaterializationStatus::Unavailable { .. } => {}
            }
        }
        if let (Some(axis), Some(AnalysisResultPayload::DcSweep { evidence })) =
            (raw_dc_axis, &self.result_payload)
            && let Some(curve) = evidence.curve_indices().next()
            && let Some(source) = waveforms.get(
                evidence
                    .trace_name(&evidence.quantities[curve.quantity], curve.member)
                    .as_str(),
            )
            && !axis.same_as(source.x)
        {
            return Err(
                "saved-output DC members differ from the solved primary sweep axis".to_owned(),
            );
        }
        Ok(())
    }
}
