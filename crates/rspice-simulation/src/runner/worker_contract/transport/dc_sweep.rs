//! DC coordinates cross as a dedicated numerical buffer; identities remain metadata.

use super::*;
use rspice_results::dc_sweep::DcCurveSelection;
use rspice_results::dc_sweep::DcNestedAxis;
use rspice_results::dc_sweep::DcSweepDirection;
use rspice_results::dc_sweep::DcSweepEvidence;
use rspice_results::dc_sweep::DcSweepFamily;
use rspice_results::dc_sweep::DcSweepQuantity;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkerDcSweepEvidence {
    source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unit: Option<String>,
    direction: DcSweepDirection,
    quantities: Vec<DcSweepQuantity>,
    family: WorkerDcSweepFamily,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum WorkerDcSweepFamily {
    Single,
    Nested { axes: Vec<WorkerDcNestedAxis> },
    Retraced,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkerDcNestedAxis {
    source: String,
    values: WorkerF64Series,
}

impl WorkerDcSweepEvidence {
    #[cfg(any(feature = "browser-worker", test))]
    pub(super) fn from_evidence(evidence: DcSweepEvidence, buffers: &mut Vec<Vec<f64>>) -> Self {
        Self {
            source: evidence.source,
            unit: evidence.unit,
            direction: evidence.direction,
            quantities: evidence.quantities,
            family: match evidence.family {
                DcSweepFamily::Single => WorkerDcSweepFamily::Single,
                DcSweepFamily::Nested { axes } => WorkerDcSweepFamily::Nested {
                    axes: axes
                        .into_iter()
                        .map(|axis| WorkerDcNestedAxis {
                            source: axis.source,
                            values: WorkerF64Series::from_vec(axis.values, buffers),
                        })
                        .collect(),
                },
                DcSweepFamily::Retraced => WorkerDcSweepFamily::Retraced,
            },
        }
    }

    pub(super) fn into_evidence(
        self,
        buffers: &mut TransferBuffers,
    ) -> Result<DcSweepEvidence, String> {
        let evidence = DcSweepEvidence {
            source: self.source,
            unit: self.unit,
            direction: self.direction,
            quantities: self.quantities,
            family: match self.family {
                WorkerDcSweepFamily::Single => DcSweepFamily::Single,
                WorkerDcSweepFamily::Nested { axes } => DcSweepFamily::Nested {
                    axes: axes
                        .into_iter()
                        .map(|axis| {
                            if matches!(axis.values, WorkerF64Series::Inline(_)) {
                                return Err("Nested DC coordinates must use a dedicated transfer \
                                            buffer"
                                    .to_owned());
                            }
                            Ok(DcNestedAxis {
                                source: axis.source,
                                values: axis.values.into_vec(buffers)?,
                            })
                        })
                        .collect::<Result<_, String>>()?,
                },
                WorkerDcSweepFamily::Retraced => DcSweepFamily::Retraced,
            },
            selection: DcCurveSelection::All,
        };
        evidence.validate()?;
        Ok(evidence)
    }
}

pub(super) fn validate_dc_transport_coverage(
    waveforms: &[WorkerWaveformTransport],
    evidence: Option<&WorkerDcSweepEvidence>,
) -> Result<(), String> {
    let evidence =
        evidence.ok_or_else(|| "Worker DC transport is missing exact curve evidence".to_owned())?;
    let members = match &evidence.family {
        WorkerDcSweepFamily::Single => 1,
        WorkerDcSweepFamily::Nested { axes } => axes
            .iter()
            .map(|axis| axis.values.len())
            .try_fold(1_usize, usize::checked_mul)
            .unwrap_or(usize::MAX),
        WorkerDcSweepFamily::Retraced => 2,
    };
    if evidence.quantities.len().checked_mul(members) != Some(waveforms.len()) {
        return Err("Worker DC curves do not cover the declared sweep space".to_owned());
    }
    Ok(())
}
